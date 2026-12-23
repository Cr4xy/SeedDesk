//! The test window drives an app through the shell's own routing: what a
//! text field takes never reaches the app, a copy reaches the clipboard, a
//! frame repaints what changed, and the clock moves only when the test says.

use std::time::{Duration, Instant, UNIX_EPOCH};

use seeddesk_app_ui::clipboard::{PasteFailure, Received, Want};

use super::super::{
    Application, Desk, DndAction, Drag, DragEnd, DropTaking, DropWish, Frame, Key, Keysym,
    PointerEvent, PointerEventKind, Window, WindowId, BTN_LEFT,
};
use super::{TestWindow, CTRL, SHIFT};
use crate::field::Field;
use crate::frames::Damage;
use crate::geom::Rect;
use crate::test_harness::{
    open_app, open_with, FieldSlot, NeverBus, SingleField, TestApp, TestHost, MONO_10,
};

const FIELD: Rect = Rect {
    x: 10,
    y: 10,
    width: 200,
    height: 20,
};

const BACKGROUND: u32 = 0xff10_2030;
const MARK: u32 = 0xffff_ffff;
const FILES: Want = Want::new(&["text/uri-list"], 4096);

/// An app that keeps what it heard, paints a mark where it was last pressed,
/// and rings once a press is half a second old.
#[derive(Default)]
struct Probe {
    field: SingleField,
    heard: Vec<String>,
    key_texts: Vec<String>,
    field_changes: usize,
    mark: Option<(i32, i32)>,
    repaints: Vec<Damage>,
    sizes: Vec<(i32, i32)>,
    scales: Vec<i32>,
    focus: Vec<bool>,
    deadline: Option<Instant>,
    rang: Option<Instant>,
    polls: usize,
    dropped: Option<Result<Received, PasteFailure>>,
    ended: Option<DragEnd>,
    shown: usize,
    close_requests: usize,
    refuse_close: bool,
    regional_layouts: usize,
}

impl Probe {
    fn new() -> Self {
        Self {
            field: SingleField::new(FIELD, 12.0, &MONO_10).focusable(),
            ..Self::default()
        }
    }
}

impl Application for Probe {
    type Fields<'a> = &'a mut SingleField;

    fn fields(&mut self, _: WindowId) -> &mut SingleField {
        &mut self.field
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        if layout_changed {
            self.regional_layouts += 1;
            super::super::lay_out_again(self, desk);
        }
        desk.redraw_all();
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        self.repaints.push(frame.repaint());
        let (width, height) = frame.logical();
        let mut canvas = frame.canvas();
        canvas.fill(Rect::new(0, 0, width, height), BACKGROUND);
        if let Some((x, y)) = self.mark {
            canvas.fill(Rect::new(x - 2, y - 2, 4, 4), MARK);
        }
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.sizes.push((width, height));
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.scales.push(scale);
    }

    fn keyboard_focus(&mut self, _: &mut Desk<Self>, _: WindowId, focused: bool) -> bool {
        self.focus.push(focused);
        true
    }

    fn field_changed(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.field_changes += 1;
    }

    fn key(&mut self, _: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        self.key_texts.push(self.field.text().to_owned());
        self.heard
            .push(format!("key {:?}", key.pressed().map(|(key, _)| key)));
        false
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, window: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } => self.heard.push("enter".to_owned()),
            PointerEventKind::Leave { .. } => self.heard.push("leave".to_owned()),
            PointerEventKind::Motion { .. } => self.heard.push(format!("motion {x} {y}")),
            PointerEventKind::Press { button, .. } => {
                self.heard.push(format!("press {x} {y}"));
                if *button == BTN_LEFT {
                    let old = self.mark.replace((x as i32, y as i32));
                    for (x, y) in old.into_iter().chain(self.mark) {
                        desk.damage(window, Damage::area(Rect::new(x - 2, y - 2, 4, 4)));
                    }
                    self.deadline = Some(desk.now() + Duration::from_millis(500));
                    if desk.modifiers().shift {
                        desk.start_drag(
                            window,
                            Drag::new(
                                vec![("text/plain".to_owned(), b"carried".to_vec())],
                                DndAction::Copy,
                            ),
                        );
                    }
                }
            }
            PointerEventKind::Release { .. } => self.heard.push(format!("release {x} {y}")),
            PointerEventKind::Axis { vertical, .. } => {
                self.heard.push(format!("wheel {}", vertical.discrete));
            }
        }
        false
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        self.deadline
            .map(|deadline| deadline.saturating_duration_since(now))
    }

    fn poll(&mut self, _: &mut Desk<Self>, now: Instant) {
        self.polls += 1;
        if self.deadline.is_some_and(|deadline| now >= deadline) {
            self.deadline = None;
            self.rang = Some(now);
        }
    }

    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.close_requests += 1;
        if !self.refuse_close {
            desk.close(window);
        }
    }

    fn frame_done(&mut self, _: &mut Desk<Self>, _: WindowId, _: u32) {
        self.shown += 1;
    }

    fn drag_over(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: f64,
        _: f64,
        offered: &[String],
    ) -> Option<DropWish> {
        DropWish::copy_of(FILES, offered)
    }

    fn drop_here(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: f64,
        _: f64,
        _: &[String],
        _: DndAction,
    ) -> DropTaking {
        DropTaking::Read(FILES)
    }

    fn drop_received(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        dropped: Result<Received, PasteFailure>,
    ) {
        self.dropped = Some(dropped);
    }

    fn drag_ended(&mut self, _: &mut Desk<Self>, ended: DragEnd) {
        self.ended = Some(ended);
    }
}

fn probe() -> TestWindow<Probe> {
    open_app(
        "test-window-probe",
        Window::new("Probe", 320, 240),
        Probe::new(),
    )
}

#[test]
fn an_early_appearance_wake_cannot_start_the_recorded_layout_or_its_hold() {
    use seeddesk_ui::appearance::{self, Client, Preferences, Store, TextSize};
    use std::sync::{mpsc, Arc};

    let previous = appearance::current();
    let directory = crate::test_support::Directory::new("recorded-appearance");
    let store = Store::new(directory.path.clone());
    let mut window = probe();
    let (send, wake) = mpsc::channel();
    window.shell.desk.appearance = Client::notifying(
        store.clone(),
        Arc::new(move || {
            let _ = send.send(());
        }),
    )
    .unwrap();
    let saved = store
        .commit(
            0,
            Preferences {
                text_size: TextSize::LARGEST,
                ..Preferences::default()
            },
        )
        .unwrap();
    // Force the reader to win the race with the cue. The clock is still
    // stopped on the previous frame when the loop hears the notification.
    wake.recv().unwrap();
    window.shell.follow_appearance(false);
    assert_eq!(window.shell.desk.appearance.snapshot().revision, 0);
    assert_eq!(window.shell.desk.appearance.deadline(), None);
    assert_eq!(window.app().regional_layouts, 0);

    let at = window.now() + Duration::from_millis(25);
    window.move_clock(at);
    window.shell.read_appearance(Client::reread);
    assert_eq!(window.shell.desk.appearance.snapshot(), &saved);
    let until = at + appearance::TARGET_SETTLE;
    assert_eq!(window.shell.desk.appearance.deadline(), Some(until));
    window.move_clock(until - Duration::from_nanos(1));
    window.shell.follow_appearance(true);
    assert_eq!(window.shell.desk.appearance.deadline(), Some(until));
    window.move_clock(until);
    window.shell.follow_appearance(true);
    assert_eq!(window.shell.desk.appearance.deadline(), None);
    assert_eq!(window.app().regional_layouts, 1);
    appearance::adopt(previous);
}

#[test]
fn a_window_opens_configured_with_the_keyboard_and_its_first_frame_painted() {
    let window = probe();
    assert_eq!(window.app().sizes, vec![(320, 240)]);
    assert_eq!(window.app().focus, vec![true]);
    assert_eq!(window.app().repaints, vec![Damage::Everything]);
    let frame = window.frame();
    assert_eq!((frame.width, frame.height, frame.scale), (320, 240, 1));
    assert_eq!(frame.at(100, 100), BACKGROUND);
    assert_eq!(window.title(), "Probe");
}

#[test]
fn a_close_request_can_be_observed_before_the_app_is_polled() {
    let mut window = probe();
    window.app_mut().refuse_close = true;
    let id = window.window();
    let polls = window.app().polls;
    window.ask_to_close_in_dispatch();
    assert_eq!(window.app().close_requests, 1);
    assert!(window.is_open(id));
    assert_eq!(
        window.app().polls,
        polls,
        "the close is dispatched without polling"
    );
    window.turn();
    assert_eq!(window.app().polls, polls + 1);
}

#[test]
fn the_last_window_is_closed_while_its_surface_still_stands() {
    let mut window = probe();
    let id = window.window();
    assert!(window.is_open(id));
    window.ask_to_close();
    assert!(!window.is_open(id));
    assert!(
        window.desk().state(id).is_some(),
        "the shell ends the process with its last surface still standing"
    );
}

#[test]
fn what_a_text_field_takes_never_reaches_the_app() {
    let mut window = probe();
    window.click(15.0, 15.0).type_text("hi");
    assert_eq!(window.app().field.text(), "hi");
    assert!(
        !window
            .app()
            .heard
            .iter()
            .any(|heard| heard.starts_with("key")),
        "the field took every letter: {:?}",
        window.app().heard
    );
    window.key(Keysym::Return);
    assert_eq!(
        window.app().heard.last().map(String::as_str),
        Some("key Some(Enter)"),
        "Enter is the window's"
    );
}

#[test]
fn a_copy_reaches_the_clipboard_and_a_paste_arrives_through_it() {
    let mut window = probe();
    window.click(15.0, 15.0).type_text("hello");
    window.chord(CTRL, Keysym::a).chord(CTRL, Keysym::c);
    assert_eq!(window.copied_text().as_deref(), Some("hello"));

    window.put_text_on_clipboard(" world");
    window.key(Keysym::End).chord(CTRL, Keysym::v);
    window.settle_transfers();
    assert_eq!(window.app().field.text(), "hello world");
}

#[test]
fn presses_motion_and_the_wheel_arrive_where_the_pointer_is() {
    let mut window = probe();
    window.click(100.0, 120.0);
    window.wheel(2, false);
    window.leave();
    assert_eq!(
        window.app().heard,
        [
            "enter",
            "press 100 120",
            "release 100 120",
            "wheel 2",
            "leave"
        ]
    );
}

#[test]
fn a_drag_moves_with_the_button_held_through_every_step() {
    let mut window = probe();
    window.drag((10.0, 100.0), (50.0, 100.0), 2);
    assert_eq!(
        window.app().heard,
        [
            "enter",
            "press 10 100",
            "motion 30 100",
            "motion 50 100",
            "release 50 100"
        ]
    );
}

#[test]
fn a_frame_repaints_only_what_changed_since_the_last() {
    let mut window = probe();
    window.click(100.0, 100.0);
    assert_eq!(
        window.app().repaints.last(),
        Some(&Damage::Area(Rect::new(98, 98, 4, 4)))
    );
    let frame = window.frame();
    assert_eq!(frame.at(100, 100), MARK);
    assert_eq!(frame.at(150, 150), BACKGROUND);

    window.click(200.0, 100.0);
    assert_eq!(
        window.app().repaints.last(),
        Some(&Damage::Area(Rect::new(98, 98, 104, 4))),
        "the old mark and the new one"
    );
    let frame = window.frame();
    assert_eq!(frame.at(100, 100), BACKGROUND, "the old mark is gone");
    assert_eq!(frame.at(200, 100), MARK);
}

#[test]
fn a_resize_and_a_new_scale_are_answered_with_a_whole_frame() {
    let mut window = probe();
    window.resize(200, 100);
    assert_eq!(window.app().sizes.last(), Some(&(200, 100)));
    let frame = window.frame();
    assert_eq!((frame.width, frame.height), (200, 100));

    window.set_scale(2);
    assert_eq!(window.app().scales, vec![2]);
    assert_eq!(window.app().repaints.last(), Some(&Damage::Everything));
    let frame = window.frame();
    assert_eq!((frame.width, frame.height, frame.scale), (400, 200, 2));
}

#[test]
fn a_configure_that_keeps_the_size_does_not_tell_the_app_its_size_again() {
    let mut window = probe();
    let told = window.app().sizes.clone();
    assert_eq!(told.len(), 1, "the first size is told");
    window.focus(false).reconfigure().focus(true).reconfigure();
    assert_eq!(
        window.app().sizes,
        told,
        "losing and regaining the keyboard leaves the size alone"
    );
    window.resize(200, 100);
    assert_eq!(window.app().sizes.last(), Some(&(200, 100)));
    window.reconfigure();
    assert_eq!(window.app().sizes.len(), told.len() + 1);
}

#[test]
fn the_clock_moves_only_when_the_test_moves_it_and_wakes_the_app_on_time() {
    let mut window = probe();
    let opened = window.now();
    window.click(50.0, 50.0);
    assert_eq!(
        window.now(),
        opened,
        "nothing a person does moves the clock"
    );
    window.advance(Duration::from_millis(400));
    assert_eq!(window.app().rang, None);
    window.advance(Duration::from_millis(400));
    assert_eq!(
        window.app().rang,
        Some(opened + Duration::from_millis(500)),
        "woken at exactly the moment it asked for"
    );
    assert_eq!(window.now(), opened + Duration::from_millis(800));
}

#[test]
fn the_time_of_day_moves_with_the_clock_from_where_the_test_set_it() {
    let mut window = probe();
    assert_eq!(window.wall(), UNIX_EPOCH, "a plain number of seconds");
    let noon = UNIX_EPOCH + Duration::from_secs(1_789_000_000);
    window.set_wall(noon).advance(Duration::from_millis(1500));
    assert_eq!(window.wall(), noon + Duration::from_millis(1500));
    assert_eq!(window.desk().wall(), window.wall());
}

#[test]
fn a_drop_is_read_through_the_clipboard_and_handed_to_the_window() {
    let mut window = probe();
    assert_eq!(
        window.drag_over(50.0, 50.0, &["text/uri-list", "text/plain"]),
        Some(DropWish::copy("text/uri-list"))
    );
    let taking = window.drop_at(
        50.0,
        50.0,
        vec![
            ("text/plain".to_owned(), b"/a".to_vec()),
            ("text/uri-list".to_owned(), b"file:///a\r\n".to_vec()),
        ],
        DndAction::Copy,
    );
    assert!(matches!(taking, DropTaking::Read(_)));
    assert_eq!(
        window.app().dropped,
        Some(Ok(Received::new(
            "text/uri-list",
            b"file:///a\r\n".to_vec()
        )))
    );
}

#[test]
fn a_drag_carried_out_of_the_window_ends_as_the_test_says() {
    let mut window = probe();
    window.move_to(40.0, 40.0).hold(SHIFT).press(BTN_LEFT);
    let (from, drag) = window.carried().expect("a drag under way");
    assert_eq!(from, window.window());
    assert_eq!(drag.payload("text/plain"), Some(&b"carried"[..]));
    window.end_carried(Some(DndAction::Copy));
    assert_eq!(window.app().ended, Some(DragEnd::Finished(DndAction::Copy)));
    assert!(window.carried().is_none());
}

#[test]
fn keys_reach_only_a_window_with_the_keyboard() {
    let mut window = probe();
    window.focus(false);
    assert_eq!(window.app().focus, vec![true, false]);
    window.key(Keysym::Return);
    assert!(window.app().heard.is_empty(), "{:?}", window.app().heard);
    window.focus(true).key(Keysym::Return);
    assert_eq!(window.app().heard, ["key Some(Enter)"]);
}

#[test]
fn a_paced_window_hears_each_frame_shown_before_it_draws_the_next() {
    let mut window = open_app(
        "test-window-probe",
        Window::new("Paced", 100, 100).paced(),
        Probe::new(),
    );
    assert_eq!(window.app().shown, 0, "its first frame is not shown yet");
    window.turn();
    assert_eq!(window.app().shown, 1);
}

#[test]
fn a_refused_resize_keeps_data_and_damage_until_a_whole_repaint_recovers() {
    let mut window = probe();
    window.click(260.0, 160.0);
    let mark = window.mark;
    let window_id = window.window();
    window
        .refuse_frame_allocations(true)
        .resize(3000, 1600)
        .set_scale(2);
    assert!(window.is_open(window_id));
    assert!(window.drawing_refused());
    assert_eq!(window.close_requests, 0);
    assert_eq!(window.mark, mark);
    assert_eq!(window.frame_allocation_attempts().last(), Some(&76_800_000));
    assert_eq!(window.drawing_notifications().len(), 1);
    assert_eq!(
        window.drawing_notifications()[0].summary,
        "Probe could not be drawn"
    );
    assert_eq!(
        window.drawing_notifications()[0].body,
        super::super::REFUSAL_BODY
    );
    assert!(window.shell.desk.state(window_id).unwrap().due.frame());
    let tries = window.frame_allocation_attempts().len();
    for _ in 0..20 {
        window.turn();
    }
    assert_eq!(window.frame_allocation_attempts().len(), tries);
    window.click(200.0, 150.0);
    assert_eq!(window.mark, mark);
    window.chord(CTRL, Keysym::new(u32::from('s')));
    assert!(window.heard.iter().any(|event| event.starts_with("key ")));
    window.app_mut().refuse_close = true;
    window.ask_to_close();
    assert_eq!(window.close_requests, 1);
    assert!(window.is_open(window_id));
    window.refuse_frame_allocations(false).resize(240, 160);
    assert!(!window.drawing_refused());
    assert_eq!(window.app().repaints.last(), Some(&Damage::Everything));
    assert_eq!(window.mark, mark);
    window.click(200.0, 150.0);
    assert_eq!(window.mark, Some((200, 150)));
}
#[test]
fn allocation_retry_backoff_is_clocked_and_capped_without_repeated_notifications() {
    let mut window = probe();
    window.refuse_frame_allocations(true).resize(400, 260);
    let initial = window.frame_allocation_attempts().len();
    for (index, delay) in [1, 2, 4, 8, 16, 30, 30].into_iter().enumerate() {
        window.advance(Duration::from_secs(delay) - Duration::from_millis(1));
        assert_eq!(window.frame_allocation_attempts().len(), initial + index);
        window.advance(Duration::from_millis(1));
        assert_eq!(
            window.frame_allocation_attempts().len(),
            initial + index + 1
        );
        assert_eq!(window.drawing_notifications().len(), 1);
    }
    window.refuse_frame_allocations(false).resize(240, 160);
    assert!(!window.drawing_refused());
    window.refuse_frame_allocations(true).resize(401, 261);
    assert_eq!(window.drawing_notifications().len(), 2);
    let attempts = window.frame_allocation_attempts().len();
    window.advance(Duration::from_secs(1));
    assert_eq!(window.frame_allocation_attempts().len(), attempts + 1);
}
#[test]
fn protocol_size_refusal_never_attempts_the_unrepresentable_allocation() {
    let mut window = probe();
    let attempts = window.frame_allocation_attempts().len();
    window.resize(i32::MAX, 2);
    assert!(window.drawing_refused());
    assert!(window.is_open(window.window()));
    assert_eq!(window.frame_allocation_attempts().len(), attempts);
}

#[test]
fn pending_regional_read_leaves_first_frame_input_and_close_dispatch_live() {
    let mut window = open_app(
        "test-window-probe",
        Window::new("regional", 300, 220),
        Probe::new(),
    );
    assert!(!window.app().repaints.is_empty());
    window.regional_changed(false);
    window.click(240.0, 100.0);
    assert_eq!(window.app().mark, Some((240, 100)));
    assert_eq!(window.app().regional_layouts, 0);
    window.regional_changed(true);
    assert_eq!(window.app().regional_layouts, 1);
    window.regional_changed(false);
    assert_eq!(window.app().regional_layouts, 1);
    window.ask_to_close();
    assert!(!window.is_open(window.window()));
}

#[test]
fn a_delivered_press_receives_its_release_after_drawing_recovers() {
    let mut window = probe();
    window.move_to(260.0, 160.0).press(BTN_LEFT);
    assert!(window.app().heard.last().unwrap().starts_with("press "));
    window.refuse_frame_allocations(true).resize(400, 260);
    assert!(window.drawing_refused());
    window.refuse_frame_allocations(false).resize(240, 160);
    assert!(!window.drawing_refused());
    window.release(BTN_LEFT);
    assert!(window.app().heard.last().unwrap().starts_with("release "));
}

#[test]
fn production_teardown_releases_app_and_desk_before_joining_a_connecting_worker() {
    use seeddesk_ui::accessibility as engine;
    use std::sync::{mpsc, Arc, Mutex};
    type Events = Arc<Mutex<Vec<&'static str>>>;
    struct ClosingApp(Events);
    impl Drop for ClosingApp {
        fn drop(&mut self) {
            self.0.lock().unwrap().push("app dropped");
        }
    }
    struct Connecting {
        entered: mpsc::Sender<()>,
        release: mpsc::Receiver<()>,
        events: Events,
    }
    impl engine::Transport for Connecting {
        type Bus = NeverBus;
        fn connect(&mut self, _: &std::path::Path, _: Duration) -> std::io::Result<NeverBus> {
            self.entered.send(()).unwrap();
            self.release.recv().unwrap();
            let mut events = self.events.lock().unwrap();
            assert_eq!(*events, ["closing", "app dropped", "desk dropped"]);
            events.push("connect released");
            Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "fixture stopped",
            ))
        }
        fn interrupter(&self, _: &NeverBus) -> std::io::Result<std::os::unix::net::UnixStream> {
            unreachable!()
        }
    }
    impl Drop for Connecting {
        fn drop(&mut self) {
            self.events.lock().unwrap().push("worker ended");
        }
    }
    let events: Events = Arc::new(Mutex::new(Vec::new()));
    let mut window = open_app(
        "test-window-probe",
        Window::new("Teardown", 100, 100),
        TestApp::new(ClosingApp(events.clone()))
            .on_closing(|s, _| s.0.lock().unwrap().push("closing")),
    );
    let (entered, connected) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (wake, _calls) = calloop::channel::channel();
    let session = crate::accessibility::Session::with_transport(
        "teardown",
        wake,
        engine::Discovery::SessionBus("/fixture-session".into()),
        Connecting {
            entered,
            release: released,
            events: events.clone(),
        },
    );
    // The channel ensures the connection is blocked before teardown begins.
    connected.recv().unwrap();
    let observed = events.clone();
    window.shell.desk.after_drop = Some(super::AfterDrop(Some(Box::new(move || {
        let mut events = observed.lock().unwrap();
        assert_eq!(*events, ["closing", "app dropped"]);
        events.push("desk dropped");
        drop(events);
        release.send(()).unwrap();
    }))));
    super::super::finish_application(window.shell, session);
    assert_eq!(
        *events.lock().unwrap(),
        [
            "closing",
            "app dropped",
            "desk dropped",
            "connect released",
            "worker ended"
        ],
        "returning from production teardown joined the released worker"
    );
}

#[test]
fn closing_one_of_two_windows_keeps_the_accessibility_session_serving() {
    let mut window = open_with(
        "test-window-probe",
        Window::new("First", 100, 100),
        |desk, _| {
            desk.open(Window::new("Second", 100, 100)).unwrap();
            Probe::new()
        },
    );

    use seeddesk_ui::accessibility as engine;
    use std::{collections::VecDeque, io, os::unix::net::UnixStream, sync::mpsc};
    struct ServingTransport {
        incoming: Option<mpsc::Receiver<Option<engine::Message>>>,
        replies: mpsc::Sender<engine::Message>,
        registered: mpsc::Sender<()>,
    }
    struct ServingBus {
        incoming: Option<mpsc::Receiver<Option<engine::Message>>>,
        replies: mpsc::Sender<engine::Message>,
        registered: mpsc::Sender<()>,
        pending: VecDeque<engine::Message>,
        serial: u32,
    }
    impl engine::Transport for ServingTransport {
        type Bus = ServingBus;
        fn connect(&mut self, socket: &std::path::Path, _: Duration) -> io::Result<ServingBus> {
            Ok(ServingBus {
                incoming: if socket == std::path::Path::new("/access") {
                    self.incoming.take()
                } else {
                    None
                },
                replies: self.replies.clone(),
                registered: self.registered.clone(),
                pending: VecDeque::new(),
                serial: 0,
            })
        }
        fn interrupter(&self, _: &ServingBus) -> io::Result<UnixStream> {
            UnixStream::pair().map(|(socket, _)| socket)
        }
    }
    impl engine::Bus for ServingBus {
        fn unique_name(&self) -> &str {
            ":1.fixture"
        }
        fn send(&mut self, mut message: engine::Message) -> io::Result<u32> {
            self.serial += 1;
            message.serial = self.serial;
            if message.kind == engine::MESSAGE_TYPE_METHOD_CALL {
                let mut reply = engine::Message::reply_to(&message);
                reply.body = match message.member.as_deref() {
                    Some("Get") => {
                        vec![engine::Value::Variant(Box::new(engine::Value::Bool(true)))]
                    }
                    Some("GetAddress") => vec![engine::Value::Str("unix:path=/access".into())],
                    Some("Embed") => {
                        self.registered.send(()).unwrap();
                        vec![engine::Value::Struct(vec![
                            engine::Value::Str(":1.registry".into()),
                            engine::Value::ObjectPath(engine::ROOT.into()),
                        ])]
                    }
                    _ => panic!("unexpected fixture call"),
                };
                self.pending.push_back(reply);
            } else if message.reply_serial.is_some_and(|serial| serial >= 100) {
                self.replies.send(message).unwrap();
            }
            Ok(self.serial)
        }
        fn wait_for_message(&mut self, _: Duration) -> io::Result<Option<engine::Message>> {
            if let Some(reply) = self.pending.pop_front() {
                return Ok(Some(reply));
            }
            self.incoming
                .as_ref()
                .expect("accessibility bus receives queries")
                .recv()
                .map_err(|_| io::Error::new(io::ErrorKind::UnexpectedEof, "fixture ended"))
        }
    }
    struct RunningSession {
        session: Option<crate::accessibility::Session>,
        incoming: mpsc::Sender<Option<engine::Message>>,
    }
    impl Drop for RunningSession {
        fn drop(&mut self) {
            self.session.as_ref().unwrap().stop();
            let _ = self.incoming.send(None);
            drop(self.session.take());
        }
    }
    let (incoming, requests) = mpsc::channel();
    let (replies, answers) = mpsc::channel();
    let (registered, registration) = mpsc::channel();
    let (wake, _calls) = calloop::channel::channel();
    let serving = RunningSession {
        session: Some(crate::accessibility::Session::with_transport(
            "two-windows",
            wake,
            engine::Discovery::SessionBus("/session".into()),
            ServingTransport {
                incoming: Some(requests),
                replies,
                registered,
            },
        )),
        incoming,
    };
    registration.recv().unwrap();
    let session = serving.session.as_ref().unwrap();
    let children = |serial| {
        // Wake the current wait first, so the next loop consumes the new snapshot.
        serving.incoming.send(None).unwrap();
        let mut query = engine::Message::call(
            ":1.fixture",
            engine::ROOT,
            engine::ACCESSIBLE,
            "GetChildren",
            vec![],
        );
        query.serial = serial;
        query.sender = Some(":1.reader".into());
        serving.incoming.send(Some(query)).unwrap();
        let reply = answers.recv().unwrap();
        assert_eq!(reply.reply_serial, Some(serial));
        reply.body[0].as_items().unwrap().len()
    };
    super::super::accessibility::refresh(&mut window.shell, session);
    assert_eq!(children(100), 2);
    let first = window.window();
    let second = window.shell.desk.windows().find(|id| *id != first).unwrap();
    window.ask_to_close();
    assert!(!window.is_open(first));
    assert!(window.is_open(second));
    super::super::accessibility::refresh(&mut window.shell, session);
    assert_eq!(
        children(101),
        1,
        "the same registered worker still serves the surviving window"
    );
}

#[test]
fn text_input_peer_delivers_only_committed_edits_and_cancels_on_local_input() {
    let mut window = probe();
    window.click(30.0, 20.0);
    window.type_text("saved");
    let committed = window.app().field.text().to_owned();
    let serial = window.text_input_serial();
    window
        .text_input_preedit("候補", 0, 6)
        .text_input_done(serial);
    assert_eq!(window.app().field.text(), committed);
    assert_eq!(window.app().field.preedit().unwrap().text, "候補");
    let serial = window.text_input_serial();
    window.text_input_commit("界").text_input_done(serial);
    assert_eq!(window.app().field.text(), "saved界");
    assert!(window.app().field.preedit().is_none());
    window.chord(CTRL, Keysym::z);
    assert_eq!(window.app().field.text(), committed);
    let serial = window.text_input_serial();
    window
        .text_input_preedit("draft", 0, 5)
        .text_input_done(serial);
    window.type_text("x");
    assert!(window.app().field.preedit().is_none());
    assert_eq!(window.app().field.text(), "savedx");
    window.text_input_commit("late").text_input_done(serial);
    assert_eq!(window.app().field.text(), "savedx");
}
#[test]
fn text_input_context_tracks_geometry_without_idle_commit_and_focus_fences_late_batches() {
    let mut window = probe();
    window.click(30.0, 20.0);
    window.type_text("aé");
    let context = window.text_input_context().unwrap().clone();
    let serial = window.text_input_serial();
    window.turn();
    assert_eq!(window.text_input_serial(), serial);
    window.set_scale(2);
    assert_eq!(
        window.text_input_context().unwrap().cursor_rectangle,
        context.cursor_rectangle,
        "protocol geometry is logical"
    );
    let active_serial = window.text_input_serial();
    window
        .text_input_preedit("候補", 0, 6)
        .text_input_done(active_serial);
    window.focus(false);
    assert!(window.app().field.preedit().is_none());
    assert!(window.text_input_context().is_none());
    window.text_input_commit("lost").text_input_done(serial);
    assert_eq!(window.app().field.text(), "aé");
    window.focus(true);
    window.app_mut().field.set("external");
    let serial = window.text_input_serial();
    window.text_input_commit("stale").text_input_done(serial);
    assert_eq!(window.app().field.text(), "external");
}

struct Pair {
    first: WindowId,
    second: WindowId,
    fields: [Field; 2],
    callbacks: usize,
}
#[test]
fn two_windows_cancel_transient_input_without_crossing_fields_or_persistence_callbacks() {
    let mut window = open_with(
        "test-window-probe",
        Window::new("First", 320, 240),
        |desk, first| {
            let second = desk.open(Window::new("Second", 320, 240)).unwrap();
            TestApp::new(Pair {
                first,
                second,
                fields: [Field::new("first"), Field::new("second")],
                callbacks: 0,
            })
            .on_fields(|s, window| {
                let index = usize::from(window != s.first);
                TestHost::Slot(FieldSlot::some(&mut s.fields[index], &MONO_10, FIELD, 12.0))
            })
            .on_paint(|s, window, frame| {
                let index = usize::from(window != s.first);
                let text = crate::text::Text::new().unwrap();
                crate::field_input::paint_line(
                    &mut frame.canvas(),
                    &text,
                    &s.fields[index],
                    FIELD,
                    12.0,
                    true,
                    MARK,
                    0xff445566,
                    MARK,
                );
            })
            .on_field_changed(|s, _, _| s.callbacks += 1)
        },
    );
    let serial = window.text_input_serial();
    let committed = window.app().callbacks;
    window
        .text_input_preedit("候補", 0, 6)
        .text_input_done(serial);
    assert_eq!(window.app().callbacks, committed);
    assert_eq!(window.app().fields[0].text(), "first");
    assert!(
        window.frame().holds(FIELD, MARK),
        "the real field paints its preedit underline"
    );
    let second = window.app().second;
    window.point_into(second).resize(320, 240).focus(true);
    assert!(window.app().fields[0].preedit().is_none());
    assert_eq!(window.app().fields[0].text(), "first");
    window.text_input_commit("stale").text_input_done(serial);
    assert_eq!(window.app().fields[1].text(), "second");
    let serial = window.text_input_serial();
    window.text_input_commit("界").text_input_done(serial);
    assert_eq!(window.app().fields[1].text(), "second界");
    assert_eq!(window.app().callbacks, committed + 1);
}

struct CustomText {
    shared_field: Field,
    in_field: bool,
    identity: u64,
    live: Option<seeddesk_ui::composition::Target>,
    text: String,
    cursor: usize,
    revision: u64,
    preedit: Option<seeddesk_ui::composition::Preedit>,
    resets: usize,
}
impl CustomText {
    fn context(&self) -> seeddesk_ui::composition::Context {
        use seeddesk_ui::composition::*;
        Context {
            target: Target {
                identity: self.identity,
                revision: self.revision,
            },
            purpose: Purpose::Normal,
            sensitive: false,
            cursor_rectangle: CursorRectangle {
                x: 20,
                y: 20,
                width: 1,
                height: 18,
            },
            surrounding: Some(
                seeddesk_ui::composition::Window::new(&self.text, self.cursor, self.cursor)
                    .unwrap()
                    .surrounding,
            ),
        }
    }
}
impl Application for CustomText {
    type Fields<'a> = FieldSlot<'a>;
    fn fields(&mut self, _: WindowId) -> FieldSlot<'_> {
        FieldSlot::when(self.in_field, &mut self.shared_field, &MONO_10, FIELD, 12.0)
    }
    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        frame.canvas().clear(BACKGROUND);
    }
    fn text_input_context(&mut self, _: WindowId) -> Option<seeddesk_ui::composition::Context> {
        if self.in_field {
            return None;
        }
        let context = self.context();
        self.live = Some(context.target);
        Some(context)
    }
    fn text_input_transaction(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        tx: &seeddesk_ui::composition::Transaction,
    ) -> bool {
        if self.live != Some(tx.target) {
            return false;
        }
        let Ok(plan) = seeddesk_ui::composition::apply(
            &self.text,
            self.cursor,
            self.cursor,
            &self.context(),
            tx,
        ) else {
            return false;
        };
        if !plan.replacements.is_empty() {
            plan.apply_to(&mut self.text);
            self.revision += 1;
        }
        self.cursor = plan.cursor;
        self.preedit = plan.preedit;
        true
    }
    fn text_input_reset(&mut self, _: &mut Desk<Self>, _: WindowId) {
        self.live = None;
        self.preedit = None;
        self.resets += 1;
    }
}
fn custom_text_window(
    shared_field: &str,
    in_field: bool,
    identity: u64,
    text: &str,
) -> TestWindow<CustomText> {
    open_app(
        "test-window-probe",
        Window::new("Custom", 320, 240),
        CustomText {
            shared_field: Field::new(shared_field),
            in_field,
            identity,
            live: None,
            text: text.into(),
            cursor: text.len(),
            revision: 0,
            preedit: None,
            resets: 0,
        },
    )
}
#[test]
fn same_custom_target_commit_revision_keeps_its_new_preedit_and_publishes_new_surrounding() {
    let mut window = custom_text_window("", false, 19, "saved");
    let serial = window.text_input_serial();
    window
        .text_input_commit("界")
        .text_input_preedit("候補", 0, 6)
        .text_input_done(serial);
    assert_eq!(window.app().text, "saved界");
    assert_eq!(window.app().revision, 1);
    assert_eq!(window.app().preedit.as_ref().unwrap().text, "候補");
    assert_eq!(window.app().resets, 0);
    let context = window.text_input_context().unwrap();
    assert_eq!(context.target.revision, 1);
    assert_eq!(context.surrounding.as_ref().unwrap().text, "saved界");
    assert_eq!(context.surrounding.as_ref().unwrap().cursor, 8);
    window.turn();
    assert_eq!(window.app().preedit.as_ref().unwrap().text, "候補");
    window.focus(false);
    assert!(window.app().preedit.is_none());
    assert_eq!(window.app().resets, 1);
}

#[test]
fn changed_custom_identity_publishes_fresh_live_context_after_reset() {
    let mut window = custom_text_window("", false, 19, "saved");
    let old = window.text_input_serial();
    window.text_input_preedit("old", 0, 3).text_input_done(old);
    window.app_mut().identity = 20;
    window.turn();
    let target = window.text_input_context().unwrap().target;
    assert_eq!(target.identity, 20);
    assert_eq!(window.app().live, Some(target));
    assert_eq!(window.app().resets, 1);
    assert!(window.app().preedit.is_none());
    // The first batch in the new context must work, without an extra idle turn.
    let serial = window.text_input_serial();
    window
        .text_input_commit("界")
        .text_input_preedit("new", 0, 3)
        .text_input_done(serial);
    assert_eq!(window.app().text, "saved界");
    assert_eq!(window.app().preedit.as_ref().unwrap().text, "new");
    assert_eq!(window.app().resets, 1);
}

#[test]
fn shared_field_to_custom_document_refreshes_live_target_after_old_reset() {
    let mut window = custom_text_window("field saved", true, 1 << 63, "document");
    let old = window.text_input_serial();
    window
        .text_input_preedit("field draft", 0, 11)
        .text_input_done(old);
    assert!(window.app().shared_field.preedit().is_some());
    window.app_mut().in_field = false;
    window.turn();
    assert!(window.app().shared_field.preedit().is_none());
    assert_eq!(window.app().shared_field.text(), "field saved");
    let target = window.text_input_context().unwrap().target;
    assert_eq!(target.identity, 1 << 63);
    assert_eq!(window.app().live, Some(target));
    assert_eq!(window.app().resets, 1);
    let serial = window.text_input_serial();
    window.text_input_commit("界").text_input_done(serial);
    assert_eq!(window.app().text, "document界");
    assert_eq!(window.app().shared_field.text(), "field saved");
}

#[test]
fn composition_commit_precedes_returned_printable_and_enter_in_one_dispatch() {
    let mut window = probe();
    window.click(30.0, 20.0);
    window.type_text("saved");
    let persistence = window.app().field_changes;
    let serial = window.text_input_serial();
    window
        .text_input_commit("界")
        .text_input_done_in_dispatch(serial)
        .key(Keysym::x);
    assert_eq!(window.app().field.text(), "saved界x");
    assert_eq!(window.app().field_changes - persistence, 2);
    assert!(window
        .app()
        .heard
        .iter()
        .all(|event| !event.starts_with("key")));
    let serial = window.text_input_serial();
    window
        .text_input_commit("é")
        .text_input_done_in_dispatch(serial)
        .key(Keysym::Return);
    assert_eq!(window.app().field.text(), "saved界xé");
    assert_eq!(window.app().key_texts, ["saved界xé"]);
    assert_eq!(window.app().field_changes - persistence, 3);
    assert_eq!(
        window
            .app()
            .heard
            .iter()
            .filter(|event| event.starts_with("key"))
            .count(),
        1,
        "Enter action runs once after committed text"
    );
    let old = window.text_input_serial();
    window.focus(false);
    window
        .text_input_commit("late")
        .text_input_done_in_dispatch(old)
        .key(Keysym::y);
    assert_eq!(window.app().field.text(), "saved界xé");
    assert_eq!(
        window
            .app()
            .heard
            .iter()
            .filter(|event| event.starts_with("key"))
            .count(),
        1
    );
}

#[test]
fn a_legacy_drop_callback_acknowledges_copy_arrival_but_never_a_move() {
    let mut window = probe();
    for (action, expected) in [(DndAction::Copy, true), (DndAction::Move, false)] {
        window.drop_at(
            50.0,
            50.0,
            vec![("text/uri-list".into(), b"file:///a".to_vec())],
            action,
        );
        assert!(window.app().dropped.as_ref().is_some_and(Result::is_ok));
        assert_eq!(window.drop_adopted(), Some(expected));
    }
}

struct Adopter {
    accept: bool,
    called: bool,
    start_another: bool,
}
impl Application for Adopter {
    type Fields<'a> = super::super::NoFields;
    fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
        super::super::NoFields
    }
    fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    fn drop_here(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: f64,
        _: f64,
        _: &[String],
        _: DndAction,
    ) -> DropTaking {
        DropTaking::Read(FILES)
    }
    fn receive_drop(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        action: DndAction,
        received: Result<Received, PasteFailure>,
    ) -> bool {
        assert_eq!(action, DndAction::Move);
        assert!(received.is_ok());
        assert_eq!(
            desk.carry.drop_adopted(),
            None,
            "source must still be waiting during adoption"
        );
        self.called = true;
        if self.start_another {
            desk.carry.dropping_on_bench(window, DndAction::Copy);
        }
        self.accept
    }
}

#[test]
fn move_completion_follows_adoption_and_cannot_finish_a_newer_pending_drop() {
    for accept in [false, true] {
        let mut window = open_app(
            "test-window-probe",
            Window::new("Drop receipt", 320, 240),
            Adopter {
                accept,
                called: false,
                start_another: true,
            },
        );
        window.drop_at(
            50.0,
            50.0,
            vec![("text/uri-list".into(), b"file:///a".to_vec())],
            DndAction::Move,
        );
        assert!(window.app().called);
        assert_eq!(window.drop_adopted(), Some(accept));
        let next = window
            .shell
            .desk
            .carry
            .take_drop()
            .expect("new pending receipt survives the callback");
        assert_eq!(next.target().1, DndAction::Copy);
        next.finish(false);
    }
}

struct DeferredAdopter {
    completion: Option<super::super::DropCompletion>,
}
impl Application for DeferredAdopter {
    type Fields<'a> = super::super::NoFields;
    fn fields(&mut self, _: WindowId) -> Self::Fields<'_> {
        super::super::NoFields
    }
    fn paint(&mut self, _: WindowId, _: &mut Frame<'_>) {}
    fn drop_here(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: f64,
        _: f64,
        _: &[String],
        _: DndAction,
    ) -> DropTaking {
        DropTaking::Read(FILES)
    }
    fn receive_drop_with_completion(
        &mut self,
        _: &mut Desk<Self>,
        _: WindowId,
        _: DndAction,
        dropped: Result<Received, PasteFailure>,
        completion: super::super::DropCompletion,
    ) {
        assert!(dropped.is_ok());
        assert!(completion.is_pending());
        self.completion = Some(completion);
    }
}
fn deferred_adopter() -> TestWindow<DeferredAdopter> {
    let mut window = open_app(
        "test-window-probe",
        Window::new("Deferred receipt", 320, 240),
        DeferredAdopter { completion: None },
    );
    window.drop_at(
        50.0,
        50.0,
        vec![("text/uri-list".into(), b"file:///a".to_vec())],
        DndAction::Move,
    );
    window
}
#[test]
fn deferred_move_waits_for_final_result_without_a_consent_timeout() {
    for success in [false, true] {
        let mut window = deferred_adopter();
        assert_eq!(window.drop_adopted(), None);
        window.advance(Duration::from_secs(3600));
        assert_eq!(window.drop_adopted(), None);
        window.app_mut().completion.take().unwrap().finish(success);
        assert_eq!(window.drop_adopted(), Some(success));
    }
}
#[test]
fn target_close_exit_and_token_drop_refuse_deferred_move_once() {
    let mut window = deferred_adopter();
    drop(window.app_mut().completion.take());
    assert_eq!(window.drop_adopted(), Some(false));
    for exit in [false, true] {
        let mut window = deferred_adopter();
        let completion = window.app_mut().completion.take().unwrap();
        if exit {
            window.shell.desk.exit();
        } else {
            window.shell.desk.close(window.target);
        }
        assert!(!completion.is_pending());
        assert_eq!(window.drop_adopted(), Some(false));
        completion.finish(true);
        assert_eq!(window.drop_adopted(), Some(false));
    }
}
#[test]
fn shell_teardown_cancels_a_completion_owned_outside_the_application() {
    let mut window = deferred_adopter();
    let completion = window.app_mut().completion.take().unwrap();
    drop(window);
    assert!(!completion.is_pending());
    completion.finish(true);
}

#[test]
fn the_toolkit_tells_the_windows_time_however_long_the_machine_takes() {
    let mut window = probe();
    assert_eq!(seeddesk_ui::clock::behaviour(), window.now());
    window.advance(Duration::from_secs(3600));
    assert_eq!(seeddesk_ui::clock::behaviour(), window.now());
    let ahead = window.now();
    drop(window);
    assert!(
        seeddesk_ui::clock::behaviour() < ahead,
        "the machine's clock again"
    );
}
