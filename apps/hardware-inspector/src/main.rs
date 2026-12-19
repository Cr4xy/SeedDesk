//! Hardware Inspector: everything this machine can say about its own hardware.
//!
//! Nothing about the window needs a compositor to be built or tested.
//! [`machine`] is the machine as a tree of files that can be read, [`probe`]
//! turns that into a [`report`] of readings, [`app`] holds the state and the
//! behaviour, [`layout`] decides where things are, [`paint`] draws them, and
//! [`inspect`] describes them for **Point at...**. The window itself is the
//! shared shell's ([`seeddesk_app_window::shell`]); this file says only what
//! this app's events do.
//!
//! The machine is read once when the window opens and again whenever it is
//! asked to be. Hardware is not read on a timer: a hardware inspector describes
//! what this computer *is*, and a processor's model number, a disk's firmware
//! revision, and a monitor's EDID do not change while somebody is reading them.
//! The few readings that do move — a temperature, a battery's charge, the load
//! — are one press of **Read again** away, and re-reading two thousand kernel
//! files once a second to keep them fresh would cost more than it told anyone.

#![forbid(unsafe_code)]

mod app;
mod fixes;
mod format;
mod help;
mod ids;
mod inspect;
mod layout;
mod locale;
#[cfg(test)]
mod locale_tests;
mod machine;
mod paint;
#[cfg(test)]
mod performance;
mod probe;
mod report;
#[cfg(test)]
mod scratch;
mod theme;
mod tooltip;

use seeddesk_app_drawing::{canvas, geom, text};

use std::time::{Duration, Instant};

use seeddesk_app_storage::owned_work::{Completion, OwnedWorkSlot, WorkerReply};
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_widgets::scroll_view::Wheel;
use seeddesk_app_widgets::split_pane;
use seeddesk_app_window::shell::calloop::channel;
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, Frame, Key, PointerEvent, PointerEventKind, WindowId,
    BTN_LEFT, BTN_RIGHT,
};

use crate::app::App;
use crate::machine::Machine;

/// The window label, which matches the catalog title.
const TITLE: &str = "Hardware Inspector";

/// This app's directory in the session's state home, where the window keeps
/// where its divider was left: the one thing it remembers between windows.
const STATE_DIRECTORY: &str = "seeddesk-hardware-inspector";

fn main() {
    let _ = shell::Arguments::new("hardware-inspector").start();
    shell::finish("hardware-inspector", run());
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    let window = shell::Window::new(
        crate::locale::text(TITLE),
        theme::INITIAL_WIDTH,
        theme::INITIAL_HEIGHT,
    )
    .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT);
    shell::run(
        seeddesk_app_ui::this_application!(),
        window,
        |desk, window| {
            let (scanned, replies) = channel::channel();
            desk.handle()
                .insert_source(
                    replies,
                    move |event, _, shell: &mut shell::Shell<Inspector>| {
                        if matches!(event, channel::Event::Msg(())) {
                            shell.app.finish_scan();
                            shell.app.start_scan();
                            shell.desk.redraw(window);
                        }
                    },
                )
                .map_err(|error| format!("cannot receive hardware readings: {error}"))?;
            // The answer itself is taken in by `poll`, after the loop turn
            // this wakes.
            let (recalled, panes_read) = channel::channel();
            desk.handle()
                .insert_source(panes_read, |_, _, _: &mut shell::Shell<Inspector>| {})
                .map_err(|error| format!("cannot learn where the divider was left: {error}"))?;
            let text = text::Text::new()?;
            let mut app = App::new(text, Machine::new());
            // Where the person left the divider beside the sidebar, read on a
            // worker so that slow storage never keeps the window from opening.
            // A divider moved before the answer is written down at once.
            let panes = split_pane::Memory::of_session(STATE_DIRECTORY).map(|memory| {
                app.sidebar_split = app.sidebar_split.clone().attached_to(&memory);
                let recall = memory.recall_later(move || {
                    let _ = recalled.send(());
                });
                (memory, recall)
            });
            let mut inspector = Inspector {
                app,
                scanned,
                scan: OwnedWorkSlot::default(),
                panes,
            };
            inspector.start_scan();
            Ok(inspector)
        },
    )
}

struct Inspector {
    app: App,
    scanned: channel::Sender<()>,
    scan: OwnedWorkSlot<(u64, Result<report::Report, app::ScanFailure>)>,
    /// Where the divider beside the sidebar was left, while a worker reads it.
    panes: Option<(split_pane::Memory, split_pane::Recall)>,
}

impl Inspector {
    /// Take in where the divider was left once the worker has read it. A
    /// divider the person took hold of meanwhile stays where they put it.
    /// Answers whether the window changed.
    fn adopt_panes(&mut self) -> bool {
        let Some(recalled) = self.panes.as_ref().and_then(|(_, recall)| recall.poll()) else {
            return false;
        };
        let Some((memory, _)) = self.panes.take() else {
            return false;
        };
        let split = &mut self.app.sidebar_split;
        let moved = split.adopt_recalled(&memory, recalled.of(split.name()));
        if moved {
            self.app.rebuild();
        }
        moved
    }

    fn start_scan(&mut self) {
        if self.scan.is_busy() {
            return;
        }
        let Some((epoch, machine)) = self.app.take_scan() else {
            return;
        };
        let (send, receive) = std::sync::mpsc::channel();
        self.scan
            .start_foreground(|| receive)
            .expect("one scan at a time");
        let wake = self.scanned.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("hardware-read".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(|| probe::report(&machine)).map_err(|_| {
                    app::ScanFailure::owned(
                        "Hardware reading stopped. Read again to retry.",
                        "Hardware reading stopped. Read again to retry.".to_owned(),
                        String::new(),
                    )
                });
                let _ = send.send((epoch, result));
                let _ = wake.send(());
            })
        {
            self.app.scan_finished(
                epoch,
                Err(app::ScanFailure::owned(
                    "Could not start hardware reading. Read again to retry.",
                    format!("Could not start hardware reading: {error}. Read again to retry."),
                    error.to_string(),
                )),
            );
            self.finish_scan();
        }
    }

    fn finish_scan(&mut self) {
        let Some(received) = self.scan.try_receive() else {
            return;
        };
        let completion = match received.reply {
            WorkerReply::Answer((epoch, result)) => {
                let completion = if result.is_ok() {
                    Completion::Succeeded
                } else {
                    Completion::Failed
                };
                self.app.scan_finished(epoch, result);
                completion
            }
            WorkerReply::Disconnected => {
                self.app.scan_stopped();
                Completion::Failed
            }
        };
        self.scan
            .accept(&received.token, completion)
            .expect("the delivered scan");
    }
}

impl Application for Inspector {
    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    type Fields<'a> = &'a mut App;

    fn fields(&mut self, _: WindowId) -> &mut App {
        &mut self.app
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        paint::frame(&mut frame.canvas(), &self.app);
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.app.text.set_scale(scale);
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        for window in desk.windows().collect::<Vec<_>>() {
            desk.set_title(window, crate::locale::text(TITLE));
        }
        if layout_changed {
            self.app.appearance_changed();
        }
    }

    fn command_toolbar(&self, _: WindowId) -> Option<seeddesk_app_widgets::commands::ToolbarArea> {
        Some(seeddesk_app_widgets::commands::ToolbarArea {
            area: layout::frame(&self.app).commands,
            icons_only: false,
        })
    }
    fn commands(&self, _: WindowId) -> seeddesk_app_widgets::commands::Table<u32> {
        seeddesk_app_widgets::commands::divider(self.app.command_table(), true)
    }
    fn command(&mut self, _: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        if action == seeddesk_app_widgets::commands::DIVIDER_COMMAND {
            if !self.commands(window).get(action).is_some_and(|c| c.enabled) {
                return false;
            }
            return {
                let frame = layout::frame(&self.app);
                split_pane::key_in_window(
                    &mut [(&mut self.app.sidebar_split, &frame.split)],
                    seeddesk_app_widgets::keys::Key::F8,
                    false,
                )
            };
        }
        self.app.run_table_command(action)
    }

    fn key_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        key: &shell::Key<'_>,
    ) -> bool {
        if let Some(entry) = self
            .commands(window)
            .matching(&key.press(), key.keysym())
            .filter(|c| c.action == seeddesk_app_widgets::commands::DIVIDER_COMMAND)
        {
            if entry.enabled {
                self.command(desk, window, entry.action);
                desk.redraw(window);
            }
            return true;
        }
        // The divider beside the sidebar takes F8 and, while it has them, the
        // keys it moves by, before the search box or the lists do.
        let Some((pressed, _)) = key.pressed() else {
            return false;
        };
        let frame = layout::frame(&self.app);
        let taken = split_pane::key_in_window(
            &mut [(&mut self.app.sidebar_split, &frame.split)],
            pressed,
            key.modifiers.control,
        );
        if taken {
            self.app.rebuild();
            desk.redraw(window);
        }
        taken
    }

    fn key(&mut self, _: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        // A held arrow key acts again, which is what makes a page of two
        // thousand readings walkable at the speed the machine says rather
        // than one line per press.
        key.pressed()
            .is_some_and(|(pressed, typed)| self.app.key(pressed, key.modifiers, typed.as_deref()))
    }

    fn typed_into_field(&mut self, _: &mut Desk<Self>, _: WindowId) {
        // Somebody typing into the search box knows what it is for.
        self.app.tooltip.dismiss();
    }

    /// The divider beside the sidebar reads the pointer before anything under
    /// its grip does. Help left standing over the panes goes once it is used.
    fn pointer_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        let frame = layout::frame(&self.app);
        let pointed = self.app.sidebar_split.pointer(&frame.split, event);
        let hidden = pointed.taken && self.app.tooltip.dismiss();
        if pointed.redraw || hidden {
            if pointed.redraw {
                self.app.rebuild();
            }
            desk.redraw(window);
        }
        pointed.taken
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved_at(x, y, desk.now())
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved_at(x, y, desk.now()) | self.app.press()
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.pointer_moved_at(x, y, desk.now()) | self.app.release()
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                self.app.pointer_moved_at(x, y, desk.now()) | self.app.secondary_press()
            }
            PointerEventKind::Axis { vertical, .. } => self.app.wheel(Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        self.app
            .sidebar_split
            .cursor()
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        // The caret and the tooltip's moment wake the window; hardware is
        // read on demand.
        self.app.tooltip.wait(now)
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if let Some(snapshot) = self.app.take_copy_request() {
            let offered = desk.clipboard().copy(snapshot.text);
            self.app.copy_finished(offered);
            desk.redraw_all();
        }
        if self.adopt_panes() {
            desk.redraw_all();
        }
        self.start_scan();
        if self.app.update_tooltip(now) {
            desk.redraw_all();
        }
    }

    fn inspect(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        inspect::payload(&self.app, x, y)
    }

    fn inventory(&mut self, _: &Desk<Self>, _: WindowId, max_nodes: u32) -> impl InventoryAnswer {
        inspect::inventory(&self.app, max_nodes)
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");

#[cfg(test)]
mod window_tests {
    use super::*;
    use seeddesk_app_window::shell::test::TestWindow;

    #[test]
    fn a_deliberate_copy_offers_the_retained_text_without_reading_again() {
        let (mut window, _scratch) = window("copy-snapshot");
        window.key(shell::Keysym::Shift_L);
        let snapshot = window.app().app.capture_copy_section().unwrap();
        let expected = snapshot.text.clone();
        window.app_mut().app.request_copy(snapshot);
        // A new report between capture and dispatch must not reinterpret any
        // retained group/row index. No scan is requested by copying.
        let app = &mut window.app_mut().app;
        app.refresh();
        app.finish_scan(Ok(report::Report::default()));
        window.advance(Duration::ZERO);
        assert_eq!(window.copied_text().as_deref(), Some(expected.as_str()));
        assert_eq!(window.app().app.copy_result, Some(true));
        assert!(!window.app().app.reading());
    }

    #[track_caller]
    fn window(name: &str) -> (TestWindow<Inspector>, scratch::Scratch) {
        let (mut app, scratch) = app::tests::app(name);
        app.select_longest();
        let window = scratch::open_inspector(app);
        assert!(window.app().app.detail_extent().scrolls());
        (window, scratch)
    }

    fn remembering(
        name: &str,
        store: &split_pane::test::SteppedStore,
    ) -> (TestWindow<Inspector>, scratch::Scratch) {
        let (app, scratch) = app::tests::app(name);
        let (scanned, _replies) = channel::channel();
        let memory = store.memory();
        let window = TestWindow::open(
            seeddesk_app_ui::this_application!(),
            shell::Window::new(crate::locale::text(TITLE), 1040, 700),
            |_, _| {
                let mut app = app;
                app.sidebar_split = app.sidebar_split.clone().attached_to(&memory);
                let recall = memory.recall_later(|| {});
                Inspector {
                    app,
                    scanned,
                    scan: OwnedWorkSlot::default(),
                    panes: Some((memory, recall)),
                }
            },
        );
        (window, scratch)
    }

    fn divider(window: &TestWindow<Inspector>) -> (f64, f64) {
        let split = layout::frame(&window.app().app).split;
        (
            f64::from(split.divider.x),
            f64::from(split.divider.centre_y()),
        )
    }

    /// Verifies slow storage neither blocks open/close nor overwrites a user-moved divider on late
    /// read completion, and coalesces intermediate writes to the latest position.
    #[test]
    fn the_window_answers_while_its_divider_memory_has_not() {
        let name = "sidebar";
        let store = split_pane::test::SteppedStore::holding(&[(name, 400)]);
        let (mut window, _scratch) = remembering("divider-pending", &store);
        assert_eq!(window.app().app.sidebar_split.name(), name);
        assert!(window.painted() > 0, "the window opened without the memory");
        assert_eq!(store.waiting(), 1, "the read is out");
        assert_eq!(store.reads(), 0);
        let before = window.app().app.sidebar_split.size(1040);

        window.type_text("cpu");
        assert_eq!(window.app().app.search.text(), "cpu");

        let (x, y) = divider(&window);
        window.drag((x, y), (x + 30.0, y), 3);
        window.drag((x + 30.0, y), (x + 50.0, y), 3);
        let moved = window.app().app.sidebar_split.chosen();
        assert_ne!(window.app().app.sidebar_split.size(1040), before);
        assert_eq!(store.waiting(), 2, "one write is out beside the read");
        assert!(store.writes().is_empty());

        assert!(store.step());
        window.advance(Duration::ZERO);
        assert!(window.app().panes.is_none(), "the answer was taken in");
        assert_eq!(window.app().app.sidebar_split.chosen(), moved);

        window.ask_to_close();
        assert!(!window.is_open(window.window()));
        assert!(store.writes().is_empty());
        store.settle();
        assert_eq!(store.writes().len(), 1, "two drags, one write");
        assert_eq!(store.panes().get(name).copied(), moved);
    }

    /// A divider nobody touched takes where it was left once the read
    /// answers, and the window is drawn again with it there.
    #[test]
    fn a_late_answer_places_an_untouched_divider() {
        let name = "sidebar";
        let store = split_pane::test::SteppedStore::holding(&[(name, 300)]);
        let (mut window, _scratch) = remembering("divider-late", &store);
        assert_eq!(window.app().app.sidebar_split.chosen(), None);
        window.advance(Duration::ZERO);
        assert!(window.app().panes.is_some(), "still waiting");
        store.settle();
        let painted = window.painted();
        window.advance(Duration::ZERO);
        assert_eq!(window.app().app.sidebar_split.chosen(), Some(300));
        assert!(window.painted() > painted);
        assert!(store.writes().is_empty(), "taking it in writes nothing");
    }

    #[test]
    fn two_half_pixel_swipes_reach_the_inspector_as_one_pixel() {
        let (mut window, _scratch) = window("window-fractions");
        let area = layout::frame(&window.app().app).detail_list;
        window.move_to(f64::from(area.x + 10), f64::from(area.centre_y()));
        window.swipe(0.5, false);
        assert_eq!(window.app().app.detail_scroll.offset(), 0);
        window.swipe(0.5, false);
        assert_eq!(window.app().app.detail_scroll.offset(), 1);
    }

    #[test]
    fn a_fractional_swipe_dismisses_help_but_zero_vertical_leaves_it_shown() {
        let (mut window, _scratch) = window("window-help-fractions");
        let area = layout::frame(&window.app().app).title;
        window.move_to(f64::from(area.centre_x()), f64::from(area.centre_y()));
        window.advance(seeddesk_app_widgets::tooltip::DELAY);
        assert!(window.app().app.tooltip.popup.is_some());
        window.swipe(0.5, true);
        assert!(window.app().app.tooltip.popup.is_some());
        window.swipe(0.0, false);
        assert!(window.app().app.tooltip.popup.is_some());
        let offset = window.app().app.detail_scroll.offset();
        window.swipe(0.5, false);
        assert!(window.app().app.tooltip.popup.is_none());
        assert_eq!(window.app().app.detail_scroll.offset(), offset);
        window.advance(seeddesk_app_widgets::tooltip::DELAY);
        assert!(window.app().app.tooltip.popup.is_none());
    }
}
