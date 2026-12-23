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

mod activation;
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

use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_drawing::{canvas, geom, text};

use std::time::{Duration, Instant, SystemTime};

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
                            let wall = shell.desk.wall();
                            shell.app.finish_scan(Some(wall));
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
            let activation = Some(activation::Listener::start(desk.now()));
            let mut inspector = Inspector {
                app,
                scanned,
                scan: OwnedWorkSlot::default(),
                panes,
                activation,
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
    /// Desktop `app_activation` subscription for opening named sections from Start search.
    activation: Option<activation::Listener>,
}

fn dirty_rect(rects: impl IntoIterator<Item = geom::Rect>) -> Option<geom::Rect> {
    let mut combined = geom::Rect::EMPTY;
    for rect in rects {
        if !rect.is_empty() {
            combined = if combined.is_empty() {
                rect
            } else {
                combined.union(rect)
            };
        }
    }
    (!combined.is_empty()).then_some(combined)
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
            self.finish_scan(None);
        }
    }

    fn finish_scan(&mut self, wall: Option<SystemTime>) {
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
                self.app.scan_finished_at(epoch, result, wall);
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
        let clip = match frame.repaint() {
            Damage::Area(area) => Some(area),
            Damage::Nothing | Damage::Everything => None,
        };
        paint::window_body(&mut frame.canvas(), &self.app, clip);
    }

    fn paint_foreground(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        paint::foreground(&mut frame.canvas(), &self.app);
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

    fn pointer(&mut self, desk: &mut Desk<Self>, window: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                let old_control = self.app.hovered();
                let old_rect =
                    old_control.map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                let old_tip = self.app.tooltip.popup.as_ref().map(|popup| popup.area);
                let changed = self.app.pointer_moved_at(x, y, desk.now());
                if !changed {
                    return false;
                }
                if self.app.take_report_applied()
                    || self.app.holding()
                    || self.app.copy_menu.is_some()
                {
                    return true;
                }
                let new_control = self.app.hovered();
                let new_rect =
                    new_control.map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                let dirty = dirty_rect([old_rect, new_rect, old_tip.unwrap_or(geom::Rect::EMPTY)]);
                if old_tip.is_some() {
                    if let Some(area) = dirty {
                        desk.damage(window, Damage::Area(area));
                        return false;
                    }
                    return true;
                }
                if old_control != new_control {
                    if let Some(area) = dirty {
                        desk.damage_look(window, Damage::Area(area));
                    }
                }
                false
            }
            PointerEventKind::Leave { .. } => {
                let old_control = self.app.hovered();
                let old_rect =
                    old_control.map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                let old_tip = self.app.tooltip.popup.as_ref().map(|popup| popup.area);
                let was_armed = self.app.buttons.armed().is_some();
                let changed = self.app.pointer_left();
                if !changed {
                    return false;
                }
                if self.app.take_report_applied() || self.app.copy_menu.is_some() {
                    return true;
                }
                let dirty = dirty_rect([old_rect, old_tip.unwrap_or(geom::Rect::EMPTY)]);
                if old_tip.is_some() || was_armed {
                    if let Some(area) = dirty {
                        desk.damage(window, Damage::Area(area));
                        return false;
                    }
                    return true;
                }
                if let Some(area) = dirty {
                    desk.damage_look(window, Damage::Area(area));
                }
                false
            }
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                let old_control = self.app.hovered();
                let old_rect =
                    old_control.map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                let old_tip = self.app.tooltip.popup.as_ref().map(|popup| popup.area);
                let moved = self.app.pointer_moved_at(x, y, desk.now());
                if self.app.take_report_applied() {
                    let _ = self.app.press();
                    return true;
                }
                if self.app.is_selectable_press() {
                    if moved {
                        let new_rect = self
                            .app
                            .hovered()
                            .map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                        if let Some(area) =
                            dirty_rect([old_rect, new_rect, old_tip.unwrap_or(geom::Rect::EMPTY)])
                        {
                            self.app.queue_damage(area);
                        }
                    }
                    self.app.press_selectable();
                    return false;
                }
                moved | self.app.press()
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                let moved = self.app.pointer_moved_at(x, y, desk.now());
                let released = self.app.release();
                moved | released | self.app.take_report_applied()
            }
            PointerEventKind::Press { button, .. } if *button == BTN_RIGHT => {
                let old_control = self.app.hovered();
                let old_rect =
                    old_control.map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                let old_tip = self.app.tooltip.popup.as_ref().map(|popup| popup.area);
                let moved = self.app.pointer_moved_at(x, y, desk.now());
                if self.app.take_report_applied() {
                    let _ = self.app.secondary_press();
                    return true;
                }
                if self.app.secondary_press() {
                    return true;
                }
                if moved {
                    let new_rect = self
                        .app
                        .hovered()
                        .map_or(geom::Rect::EMPTY, |control| self.app.control_rect(control));
                    if let Some(area) =
                        dirty_rect([old_rect, new_rect, old_tip.unwrap_or(geom::Rect::EMPTY)])
                    {
                        self.app.queue_damage(area);
                    }
                }
                false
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
        // The caret, tooltip delay and activation listener wake the window;
        // hardware is read on demand.
        match (
            self.app.tooltip.wait(now),
            self.activation
                .as_ref()
                .and_then(|listener| listener.wait(now)),
        ) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if let Some(area) = self.app.take_pending_damage() {
            for window in desk.windows().collect::<Vec<_>>() {
                desk.damage(window, Damage::Area(area));
            }
        }
        if let Some(listener) = self.activation.as_mut() {
            let handle = desk.handle().clone();
            let mut changed = false;
            for section in listener.poll(now, &handle) {
                changed |= self.app.open_section(&section);
            }
            if changed {
                desk.redraw_all();
            }
        }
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

    fn inspect_foreground(
        &mut self,
        _: &Desk<Self>,
        _: WindowId,
        x: f64,
        y: f64,
    ) -> Option<impl serde::Serialize> {
        inspect::foreground_payload(&self.app, x, y)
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
                    activation: None,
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

    #[test]
    fn plain_drag_and_double_click_select_reading_text_even_with_tooltip_or_sidebar_focus() {
        let (mut window, _scratch) = window("plain-text-selection");
        window.app_mut().app.select_id("overview");
        window.repaint();
        assert_eq!(window.app().app.focus, app::Focus::Sidebar);

        let index = window
            .app()
            .app
            .lines
            .iter()
            .position(|placed| matches!(placed.line, app::Line::Reading { .. }))
            .expect("a reading row");
        let frame = layout::frame(&window.app().app);
        let row = layout::line_row(&frame, &window.app().app, index);
        let (_, value_area) = layout::reading(row);

        // Trigger a hover tooltip on the reading while focus is still in the sidebar.
        let y = f64::from(value_area.centre_y());
        let start_x = f64::from(value_area.x + 2);
        let end_x = f64::from(value_area.x + 120);
        window.move_to(start_x, y);
        window.advance(seeddesk_app_widgets::tooltip::DELAY);
        assert!(
            window.app().app.tooltip.popup.is_some(),
            "tooltip is open before pressing"
        );

        // Plain drag (no Alt) across the value must select text and clear the tooltip.
        window.drag((start_x, y), (end_x, y), 6);
        assert!(
            window.app().app.tooltip.popup.is_none(),
            "tooltip dismissed after selection press"
        );
        let ctrl = seeddesk_app_window::shell::Modifiers {
            ctrl: true,
            ..Default::default()
        };
        window.chord(ctrl, shell::Keysym::c);
        let copied = window
            .copied_text()
            .expect("plain drag selected and copied reading text");
        assert!(!copied.trim().is_empty());

        // Double-clicking a word selects it without needing Alt.
        window.double_click(f64::from(value_area.x + 12), y);
        window.chord(ctrl, shell::Keysym::c);
        let word = window
            .copied_text()
            .expect("double-click selected and copied a word");
        assert!(!word.trim().is_empty());
    }

    #[test]
    fn right_click_copy_value_copies_plain_value_and_sidebar_keeps_shell_copy_menu() {
        let (app, _scratch) = app::tests::app("copy-value");
        let mut window = scratch::open_inspector(app);
        let index = window
            .app()
            .app
            .lines
            .iter()
            .position(|placed| matches!(placed.line, app::Line::Reading { .. }))
            .expect("a reading row");
        let expected_value = match window.app().app.lines[index].line {
            app::Line::Reading { group, row, .. } => {
                window.app().app.report.categories[window.app().app.selected].groups[group].rows
                    [row]
                    .display_value()
                    .into_owned()
            }
            _ => unreachable!(),
        };
        let frame = layout::frame(&window.app().app);
        let row = layout::line_row(&frame, &window.app().app, index);
        window.move_to(f64::from(row.centre_x()), f64::from(row.centre_y()));
        window.press(BTN_RIGHT);
        window.release(BTN_RIGHT);
        let menu = layout::copy_menu(&window.app().app).expect("copy menu opened");
        let value_row = menu
            .rows
            .iter()
            .position(|r| r.action() == Some(app::CopyChoice::Value))
            .expect("Copy value item");
        let target = menu.placed.rows[value_row];
        window.click(f64::from(target.centre_x()), f64::from(target.centre_y()));
        window.advance(Duration::ZERO);
        assert_eq!(
            window.copied_text().as_deref(),
            Some(expected_value.as_str())
        );

        // With copy_feedback showing, right-clicking a sidebar item must not be swallowed
        // so the shell can open its own "Copy text" menu.
        assert!(window.app().app.copy_feedback.is_some());
        let first_tree = window.app().app.tree_layout().rows[0].visible;
        window.move_to(
            f64::from(first_tree.centre_x()),
            f64::from(first_tree.centre_y()),
        );
        window.press(BTN_RIGHT);
        window.release(BTN_RIGHT);
        assert!(window.app().app.copy_menu.is_none());
    }

    #[test]
    fn hovering_across_readings_uses_partial_look_damage_without_rewalking_inventory() {
        let (mut window, _scratch) = window("hover-look-damage");
        window.screen_reader();
        let rows: Vec<usize> = window
            .app()
            .app
            .lines
            .iter()
            .enumerate()
            .filter_map(|(i, p)| matches!(p.line, app::Line::Reading { .. }).then_some(i))
            .take(2)
            .collect();
        assert_eq!(rows.len(), 2);
        let frame = layout::frame(&window.app().app);
        let first = layout::line_row(&frame, &window.app().app, rows[0]);
        let second = layout::line_row(&frame, &window.app().app, rows[1]);
        window.move_to(f64::from(first.centre_x()), f64::from(first.centre_y()));
        let inventory_before = inspect::inventory(&window.app().app, 512);
        let described_before = window.described();

        window.move_to(f64::from(second.centre_x()), f64::from(second.centre_y()));
        assert!(
            matches!(window.repainted(), Damage::Area(_)),
            "row hover should emit partial Area damage, got {:?}",
            window.repainted()
        );
        assert_eq!(
            window.described(),
            described_before,
            "visual-only row hover must not re-walk accessibility inventory"
        );
        let inventory_after = inspect::inventory(&window.app().app, 512);
        assert_eq!(
            serde_json::to_value(&inventory_before.nodes).unwrap(),
            serde_json::to_value(&inventory_after.nodes).unwrap()
        );
    }

    #[test]
    fn empty_search_shows_jump_buttons_and_enter_opens_first_matching_section() {
        let (app, _scratch) = app::tests::app("search-jumps");
        let mut window = scratch::open_inspector(app);
        assert_eq!(window.app().app.selected_id(), Some("overview"));

        // "spectre_v1" exists on Processor but not on Overview.
        window.type_text("spectre_v1");
        assert!(window.app().app.lines.is_empty());
        let frame = layout::frame(&window.app().app);
        let empty = layout::empty_search(&frame, &window.app().app);
        assert!(
            !empty.jumps.is_empty(),
            "empty search should offer jump chips for sections with matches"
        );
        let (first_cat, _, first_rect) = empty.jumps[0].clone();
        assert_eq!(
            window.app().app.report.categories[first_cat].id,
            "processor"
        );

        // Clicking a jump button opens that section.
        window.click(
            f64::from(first_rect.centre_x()),
            f64::from(first_rect.centre_y()),
        );
        assert_eq!(window.app().app.selected_id(), Some("processor"));
        assert!(!window.app().app.lines.is_empty());

        // Switching back to Overview, focusing search, and pressing Enter also jumps.
        window.app_mut().app.select_id("overview");
        window.repaint();
        assert!(window.app().app.lines.is_empty());
        let search_box = layout::frame(&window.app().app).search.text;
        window.click(
            f64::from(search_box.centre_x()),
            f64::from(search_box.centre_y()),
        );
        window.key(shell::Keysym::Return);
        assert_eq!(window.app().app.selected_id(), Some("processor"));
        assert!(!window.app().app.lines.is_empty());
    }

    #[test]
    fn overview_drivers_and_firmware_open_button_jumps_while_text_stays_selectable() {
        let (app, _scratch) = app::tests::app("overview-open-link");
        let mut window = scratch::open_inspector(app);
        assert_eq!(window.app().app.selected_id(), Some("overview"));
        let linked_index = window
            .app()
            .app
            .lines
            .iter()
            .position(|placed| match placed.line {
                app::Line::Reading { group, row, .. } => {
                    window.app().app.report.categories[0].groups[group].rows[row].target
                        == Some("readiness")
                }
                _ => false,
            })
            .expect("Overview has a Drivers and firmware link row");
        let frame = layout::frame(&window.app().app);
        let row_rect = layout::line_row(&frame, &window.app().app, linked_index);
        let (_, value_rect, open_rect) =
            layout::reading_parts(row_rect, &window.app().app.text, true);
        assert!(!open_rect.is_empty());

        // Clicking the value text does not jump away.
        window.click(
            f64::from(value_rect.x + 10),
            f64::from(value_rect.centre_y()),
        );
        assert_eq!(window.app().app.selected_id(), Some("overview"));

        // Clicking the explicit Open button jumps to Drivers and firmware.
        window.click(
            f64::from(open_rect.centre_x()),
            f64::from(open_rect.centre_y()),
        );
        assert_eq!(window.app().app.selected_id(), Some("readiness"));
    }

    #[test]
    fn copy_for_bug_report_omits_serials_mac_and_host_name() {
        let (app, _scratch) = app::tests::app("bug-report-copy");
        let mut window = scratch::open_inspector(app);
        window.chord(
            seeddesk_app_window::shell::Modifiers {
                ctrl: true,
                shift: true,
                ..Default::default()
            },
            shell::Keysym::p,
        );
        window.type_text("bug report");
        window.key(shell::Keysym::Return);
        window.advance(Duration::ZERO);
        let copied = window.copied_text().expect("bug report copied");
        assert!(copied.contains("Test Linux"));
        assert!(copied.contains("7.0.0-test"));
        assert!(copied.contains("A Test Processor"));
        assert!(copied.contains("amdgpu"));
        assert!(copied.contains("3440x1440"));
        assert!(!copied.contains("workbench"), "must omit host name");
        assert!(
            !copied.contains("02:00:00:00:00:01"),
            "must omit MAC address"
        );
    }

    #[test]
    fn scan_records_last_read_time_and_pending_activation_section() {
        let scratch = app::tests::machine("pending-activation");
        let machine = scratch.machine();
        let mut app = App::new(text::Text::new().expect("font parses"), machine.clone());
        app.resized(1040, 700);
        app.time_zone = seeddesk_app_services::localtime::TimeZone::utc();
        assert!(!app.open_section("processor"));
        assert_eq!(app.pending_section.as_deref(), Some("processor"));

        let (epoch, _) = app.take_scan().expect("initial scan");
        let at = SystemTime::UNIX_EPOCH + Duration::from_secs(12 * 3600 + 34 * 60);
        app.scan_finished_at(epoch, Ok(probe::report(&machine)), Some(at));
        assert_eq!(app.selected_id(), Some("processor"));
        assert_eq!(app.last_read_text().as_deref(), Some("12:34"));

        let status = paint::status_text(&app);
        assert!(
            status.contains("Read at 12:34"),
            "status bar should show last-read timestamp, got {status:?}"
        );
        seeddesk_app_services::regional::with_preferences(&scratch::german(), || {
            let de_status = paint::status_text(&app);
            assert!(
                de_status.contains("Stand 12:34"),
                "German status bar should show Stand 12:34, got {de_status:?}"
            );
            assert_eq!(crate::locale::text("Open"), "Öffnen");
            assert_eq!(crate::locale::text("Copy value"), "Wert kopieren");
            assert_eq!(
                crate::locale::text("Copy for bug report"),
                "Für Fehlerbericht kopieren"
            );
        });
    }

    #[test]
    fn hide_gaps_updates_visible_search_match_counts_and_foreground_overlay_inspects() {
        let (mut app, _scratch) = app::tests::app("gaps-and-overlay");
        // Add a gap row matching a unique query so we can verify show_gaps changes match counts.
        let mut group = report::Group::new("Gap check", app::App::PAGE_DEFINITION);
        group.toned("UniqueGapProbe", "\u{2014}", report::Tone::Absent);
        group.row("UniqueVisibleProbe", "value");
        app.report.categories[0].groups.push(group);
        app.search_for("Unique");
        assert_eq!(app.category_matches[0], 2);
        app.show_gaps = false;
        app.rebuild();
        assert_eq!(app.category_matches[0], 1);

        let mut window = scratch::open_inspector(app);
        let row_index = window
            .app()
            .app
            .lines
            .iter()
            .position(|placed| matches!(placed.line, app::Line::Reading { .. }))
            .expect("a visible reading");
        let frame = layout::frame(&window.app().app);
        let row = layout::line_row(&frame, &window.app().app, row_index);
        window.move_to(f64::from(row.centre_x()), f64::from(row.centre_y()));
        window.press(BTN_RIGHT);
        window.release(BTN_RIGHT);
        let menu = layout::copy_menu(&window.app().app).expect("copy menu");
        let panel = menu.placed.panel;
        assert!(
            inspect::foreground_payload(
                &window.app().app,
                f64::from(panel.centre_x()),
                f64::from(panel.centre_y()),
            )
            .is_some(),
            "foreground inspection reports open copy menu"
        );
    }
}
