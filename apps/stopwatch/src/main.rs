//! All app logic lives in compositor-independent modules; main only wires shell events.
//! The clock tick beat runs on the shell's own clock so tests step a running clock
//! deterministically.

#![forbid(unsafe_code)]

mod activation;
mod app;
mod art;
mod background;
mod clock;
mod desktop;
#[cfg(test)]
mod fixture;
mod format;
mod functions;
mod geom;
mod inspect;
mod layout;
mod locale;
#[cfg(test)]
mod locale_tests;
mod model;
mod owner;
mod paint;
#[cfg(test)]
mod performance;
mod setter;
mod sound;
mod startup_state;
mod store;
mod theme;
mod warn;

use seeddesk_lock_card as lock_card;
mod lockcard;

use std::time::{Duration, Instant};

use seeddesk_app_drawing::frames::Damage;
use seeddesk_app_drawing::text::Text;
use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_ui::inventory::InventoryAnswer;
use seeddesk_app_widgets::animation::Beat;
use seeddesk_app_window::notifications;
use seeddesk_app_window::shell::{
    self, Application, CursorShape, Desk, Frame, FrameTrigger, Key, PointerEvent, PointerEventKind,
    WindowId, BTN_LEFT,
};

use crate::app::{App, TickDamage};
use crate::store::Store;

/// The window label, which matches the catalog title.
const TITLE: &str = "Stopwatch";

/// 10 Hz redraw cadence for running clocks: keeps second-precision digits within 0.1s and ring
/// motion smooth at 1/3 the wakeups of drawing hundredths.
const TICK: Duration = Duration::from_millis(100);

/// Countdown remaining threshold below which a long timer switches from 1 Hz to 10 Hz wakeups so
/// the final stretch and zero crossing feel crisp.
const FAST_COUNTDOWN_REMAINING: u64 = 30_000;

/// Next adaptive wakeup for standalone countdowns (when the stopwatch is not running):
/// short timers (`<= 60 s` total) or the last 30 s wake at 10 Hz, while longer running timers and
/// ringing overtime timers wake on whole-second digit transitions and the amber threshold.
fn countdown_delay(session: &crate::model::Session, now_ms: u64) -> Option<Duration> {
    let tick_ms = u64::try_from(TICK.as_millis()).unwrap_or(100);
    let mut earliest: Option<u64> = None;
    let mut note = |ms: u64| {
        earliest = Some(earliest.map_or(ms, |current| current.min(ms)));
    };
    for timer in &session.countdowns {
        match timer.countdown {
            crate::model::Countdown::Running(deadline) => {
                let remaining = deadline.ends.saturating_sub(now_ms);
                if remaining == 0
                    || remaining <= FAST_COUNTDOWN_REMAINING
                    || deadline.total <= theme::CLOSING_AT_MILLIS
                {
                    note(tick_ms);
                } else {
                    let mut delay = (remaining % crate::format::SECOND) + 1;
                    if remaining > theme::CLOSING_AT_MILLIS {
                        delay = delay.min(remaining - theme::CLOSING_AT_MILLIS);
                    }
                    note(delay.max(1));
                }
            }
            crate::model::Countdown::Ringing(ran_out) => {
                let overtime = now_ms.saturating_sub(ran_out.at);
                let delay = crate::format::SECOND - (overtime % crate::format::SECOND);
                note(delay.max(1));
            }
            crate::model::Countdown::Idle | crate::model::Countdown::Held(_) => {}
        }
    }
    earliest.map(Duration::from_millis)
}

fn main() {
    // The half of this app that keeps watching after the window is shut.
    // SeedDesk starts it as the session starts, because this app's manifest
    // declares a background half.
    let _ = shell::Arguments::new("stopwatch")
        .background(|| {
            if let Err(reason) = seeddesk_app_services::private_bus::enter(TITLE) {
                eprintln!("stopwatch: {reason}");
            }
            background::run()
        })
        .start();
    if let Err(reason) = seeddesk_app_services::private_bus::enter(TITLE) {
        eprintln!("stopwatch: {reason}");
    }
    shell::finish("stopwatch", run());
}

fn window() -> shell::Window {
    shell::Window::new(
        crate::locale::text(TITLE),
        theme::INITIAL_WIDTH,
        theme::INITIAL_HEIGHT,
    )
    .minimum(theme::MINIMUM_WIDTH, theme::MINIMUM_HEIGHT)
}

fn run() -> Result<(), Box<dyn std::error::Error>> {
    shell::run(
        seeddesk_app_ui::this_application!(),
        window(),
        |desk, window| {
            let text = Text::new()?;
            let store = Store::locate_default()?;
            let now = background::moment(desk.wall());
            let app = App::new(
                text,
                store.clone(),
                crate::model::Session::default(),
                TimeZone::local(),
                now,
            );
            let mailbox = std::sync::Arc::new(std::sync::Mutex::new((
                None::<owner::Event>,
                false,
                None::<owner::Event>,
            )));
            let receiving = mailbox.clone();
            let replies =
                notifications::event_channel(desk, move |clock: &mut Stopwatch, desk, ()| {
                    let event = {
                        let mut mailbox =
                            receiving.lock().unwrap_or_else(|error| error.into_inner());
                        mailbox.1 = false;
                        (mailbox.2.take(), mailbox.0.take())
                    };
                    clock.app.input_now = desk.now();
                    clock.countdown_due = None;
                    if let Some(divider) = event.0 {
                        clock.app.clock_event(divider);
                    }
                    if let Some(event) = event.1 {
                        clock.app.clock_event(event);
                    }
                    if clock.app.clock_exit() {
                        desk.close(clock.window);
                    } else {
                        desk.redraw(clock.window);
                    }
                })?;
            let client = owner::Client::start(store, move |mut event| {
                let (old, wake) = {
                    let mut mailbox = mailbox.lock().unwrap_or_else(|error| error.into_inner());
                    let old = if matches!(event, owner::Event::Divider { .. }) {
                        mailbox.2.replace(event)
                    } else {
                        let old = mailbox.0.take();
                        // A refresh cannot erase the one admitted action's receipt.
                        if let (Some(owner::Event::State(previous)), owner::Event::State(current)) =
                            (&old, &mut event)
                        {
                            if current.receipt.is_none() {
                                current.receipt.clone_from(&previous.receipt);
                            }
                        }
                        mailbox.0 = Some(event);
                        old
                    };
                    let wake = !mailbox.1;
                    mailbox.1 = true;
                    (old, wake)
                };
                drop(old);
                !wake || replies.send(()).is_ok()
            })?;
            let mut clock = Stopwatch::new(app, window);
            clock.app.connected(client);
            let (asks, asked) = shell::calloop::channel::channel();
            desk.handle()
                .insert_source(asked, |event, (), shell: &mut shell::Shell<Stopwatch>| {
                    if let shell::calloop::channel::Event::Msg(tab) = event {
                        shell.app.app.input_now = shell.desk.now();
                        if shell.app.app.activate_tab(tab) {
                            shell.desk.redraw(shell.app.window);
                        }
                    }
                })
                .map_err(|error| error.error)?;
            if let Err(error) = activation::start(&asks) {
                eprintln!("stopwatch: this window cannot be told which tab to show: {error}");
            }
            Ok(clock)
        },
    )
}

struct Stopwatch {
    app: App,
    window: WindowId,
    beat: Beat,
    stepped: u64,
    /// Next adaptive wakeup when only countdowns are counting (wakes at whole-second
    /// boundaries for long timers instead of 10 Hz).
    countdown_due: Option<Instant>,
}

#[cfg(test)]
impl std::ops::Deref for Stopwatch {
    type Target = App;

    fn deref(&self) -> &App {
        &self.app
    }
}

#[cfg(test)]
impl std::ops::DerefMut for Stopwatch {
    fn deref_mut(&mut self) -> &mut App {
        &mut self.app
    }
}

impl Stopwatch {
    fn new(app: App, window: WindowId) -> Self {
        Self {
            app,
            window,
            beat: Beat::new(TICK),
            stepped: 0,
            countdown_due: None,
        }
    }

    fn flush_copy(&mut self, desk: &mut Desk<Self>) {
        if let Some(text) = self.app.take_copy() {
            desk.clipboard().copy(text);
        }
    }

    /// Starts or stops the tick beat so idle windows never wake periodically; running stopwatches
    /// wake at 10 Hz, while standalone countdowns adapt to whole-second boundaries for long timers
    /// and 10 Hz for short or closing countdowns.
    fn follow_the_clock(&mut self, desk: &mut Desk<Self>, now: Instant) {
        if self.app.session.stopwatch.is_running() {
            self.countdown_due = None;
            self.beat.run(now);
            let steps = self.beat.steps(now);
            if steps != self.stepped {
                self.stepped = steps;
                self.step(desk);
            }
        } else if self.app.is_counting() {
            self.beat.stop();
            self.stepped = 0;
            if self.countdown_due.is_some_and(|due| now >= due) {
                self.countdown_due = None;
                self.step(desk);
            }
            if self.countdown_due.is_none() && self.app.is_counting() {
                let now_ms = background::moment(desk.wall());
                self.countdown_due = countdown_delay(&self.app.session, now_ms).map(|d| now + d);
            }
        } else {
            self.beat.stop();
            self.stepped = 0;
            self.countdown_due = None;
        }
    }

    /// Advances the running clock; steady ticks damage only the dial rects so neither the app nor
    /// compositor repaints/blends unchanged background.
    fn step(&mut self, desk: &mut Desk<Self>) {
        #[cfg(test)]
        let damage = crate::fixture::advance(&mut self.app, background::moment(desk.wall()));
        #[cfg(not(test))]
        let damage = self.app.tick(background::moment(desk.wall()));
        match damage {
            TickDamage::None => {}
            TickDamage::Face => {
                desk.note(self.window, FrameTrigger::Clock);
                desk.damage(
                    self.window,
                    Damage::area(layout::compute(&self.app).dials()),
                );
            }
            TickDamage::Full => {
                desk.note(self.window, FrameTrigger::Clock);
                desk.redraw(self.window);
            }
        }
    }
}

impl Application for Stopwatch {
    fn commands(&self, _: WindowId) -> seeddesk_app_widgets::commands::Table<u32> {
        if let Some(question) = self.app.close_question() {
            return question.commands().map(|action| 10_000 + action as u32);
        }
        seeddesk_app_widgets::commands::divider(
            self.app.command_table(),
            self.app.command_dividers_available(),
        )
    }
    fn command(&mut self, desk: &mut Desk<Self>, window: WindowId, action: u32) -> bool {
        self.app.input_now = desk.now();
        self.app.now = background::moment(desk.wall());
        if let Some(question) = self.app.close_question() {
            if let seeddesk_app_documents::document::question::Outcome::Answered(answer) =
                question.command(action.saturating_sub(10_000) as usize)
            {
                self.app.answer_clock_close(answer);
            }
            desk.redraw(window);
            return true;
        }
        if action == seeddesk_app_widgets::commands::DIVIDER_COMMAND {
            if !self.commands(window).get(action).is_some_and(|c| c.enabled) {
                return false;
            }
            return {
                self.app
                    .divider_key(seeddesk_app_widgets::keys::Key::F8, false)
            };
        }
        let handled = self.app.run_table_command(action);
        self.flush_copy(desk);
        handled
    }
    fn keeps_startup_state(&self) -> bool {
        true
    }
    fn startup_state(&self, window: WindowId) -> Option<serde_json::Value> {
        (window == self.window)
            .then(|| startup_state::of(&self.app))
            .flatten()
    }
    fn restore_startup_state(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        state: serde_json::Value,
    ) {
        if window != self.window {
            return;
        }
        self.app.input_now = desk.now();
        if startup_state::restore(&mut self.app, &state) {
            desk.redraw(window);
        }
    }
    fn functions(&self, _: WindowId) -> Vec<seeddesk_app_window::app_calls::Function> {
        functions::declared()
    }
    fn call_function(
        &mut self,
        desk: &mut Desk<Self>,
        _: WindowId,
        call: &seeddesk_app_window::app_calls::Call,
    ) -> seeddesk_app_window::app_calls::Answer {
        self.app.now = background::moment(desk.wall());
        functions::call(&self.app, call)
    }
    fn about(&self) -> Option<seeddesk_app_window::about::Info> {
        Some(seeddesk_app_window::app_about!("icon.png"))
    }

    type Fields<'a> = &'a mut App;

    fn fields(&mut self, _: WindowId) -> &mut App {
        &mut self.app
    }

    fn paint(&mut self, _: WindowId, frame: &mut Frame<'_>) {
        // Everything from the clearing of the background to the ring's own
        // rasterizer is held inside the box the frame says has gone stale.
        let size = crate::geom::Rect::new(0, 0, self.app.width, self.app.height);
        if let Some(view) = &mut self.app.view {
            if let Some(question) = &mut view.question {
                question.lay_out(size, &self.app.text);
            }
        }
        paint::frame(&mut frame.canvas(), &self.app);
    }

    fn resized(&mut self, _: &mut Desk<Self>, _: WindowId, width: i32, height: i32) {
        self.app.resized(width, height);
    }

    fn scale_changed(&mut self, _: &mut Desk<Self>, _: WindowId, scale: i32) {
        self.app.text.set_scale(scale);
    }

    fn key_before_commands(
        &mut self,
        desk: &mut Desk<Self>,
        _: WindowId,
        key: &shell::Key<'_>,
    ) -> bool {
        self.app.input_now = desk.now();
        if let Some(question) = self.app.close_question_mut() {
            if let Some((pressed, _)) = key.pressed() {
                let outcome = question.key(pressed, key.modifiers);
                if let seeddesk_app_documents::document::question::Outcome::Answered(answer) =
                    outcome
                {
                    self.app.answer_clock_close(answer);
                }
                desk.redraw(self.window);
            }
            return true;
        }
        self.app.hushed()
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
        // The divider above the laps takes F8 and, while it has them, the
        // keys it moves by, before a field or the window does.
        let Some((pressed, _)) = key.pressed() else {
            return false;
        };
        let taken = self.app.divider_key(pressed, key.modifiers.control);
        if taken {
            desk.redraw(window);
        }
        taken
    }

    fn appearance_changed(&mut self, desk: &mut Desk<Self>, layout_changed: bool) {
        for window in desk.windows().collect::<Vec<_>>() {
            desk.set_title(window, crate::locale::text(TITLE));
        }
        if layout_changed {
            self.app.language_changed();
        }
    }

    fn key(&mut self, desk: &mut Desk<Self>, _: WindowId, key: &Key<'_>) -> bool {
        // A key press is answered at the moment it happened rather than at the
        // moment of the last frame: a lap taken between two frames is a lap
        // taken when the key went down.
        self.app.input_now = desk.now();
        self.app.now = background::moment(desk.wall());
        let handled = key
            .pressed()
            .is_some_and(|(pressed, typed)| self.app.key(pressed, key.modifiers, typed.as_deref()));
        self.flush_copy(desk);
        handled
    }

    fn pointer_before_fields(
        &mut self,
        desk: &mut Desk<Self>,
        window: WindowId,
        event: &PointerEvent,
    ) -> bool {
        self.app.input_now = desk.now();
        let size = crate::geom::Rect::new(0, 0, self.app.width, self.app.height);
        if self.app.close_question().is_some() {
            let text = &self.app.text;
            let view = self.app.view.as_mut().expect("question view");
            let question = view.question.as_mut().expect("question");
            question.lay_out(size, text);
            question.pointer_moved(if matches!(event.kind, PointerEventKind::Leave { .. }) {
                None
            } else {
                Some((event.position.0 as i32, event.position.1 as i32))
            });
            let outcome = match event.kind {
                PointerEventKind::Press {
                    button: BTN_LEFT, ..
                } => {
                    question.press();
                    None
                }
                PointerEventKind::Release {
                    button: BTN_LEFT, ..
                } => Some(question.release()),
                _ => None,
            };
            if let Some(seeddesk_app_documents::document::question::Outcome::Answered(answer)) =
                outcome
            {
                self.app.answer_clock_close(answer);
            }
            desk.redraw(window);
            return true;
        }
        if matches!(
            event.kind,
            PointerEventKind::Press {
                button: BTN_LEFT,
                ..
            }
        ) && self.app.clock_ringing()
            && self.app.target_at(event.position.0, event.position.1) != Some(app::Target::Chime)
        {
            self.app.input_now = desk.now();
            self.app.now = background::moment(desk.wall());
            self.app.hushed();
            desk.redraw(window);
            return true;
        }
        // A press on the divider's grip is the divider's, whatever lies under
        // the edge of its grip.
        let pointed = self.app.divider_pointer(event.position, &event.kind);
        if pointed.redraw {
            desk.redraw(window);
        }
        pointed.taken
    }

    fn pointer(&mut self, desk: &mut Desk<Self>, _: WindowId, event: &PointerEvent) -> bool {
        let (x, y) = event.position;
        match &event.kind {
            PointerEventKind::Enter { .. } | PointerEventKind::Motion { .. } => {
                self.app.pointer_moved(x, y)
            }
            PointerEventKind::Leave { .. } => self.app.pointer_left(),
            PointerEventKind::Press { button, .. } if *button == BTN_LEFT => {
                // The moment the button went down is the moment the clock is
                // started or lapped at, not the moment of the last frame
                // drawn before it.
                self.app.input_now = desk.now();
                self.app.now = background::moment(desk.wall());
                self.app.pointer_moved(x, y) | self.app.press()
            }
            PointerEventKind::Release { button, .. } if *button == BTN_LEFT => {
                self.app.input_now = desk.now();
                self.app.now = background::moment(desk.wall());
                self.app.pointer_moved(x, y) | self.app.release()
            }
            PointerEventKind::Axis { vertical, .. } => self
                .app
                .wheel(seeddesk_app_widgets::scroll_view::Wheel::of(vertical)),
            PointerEventKind::Press { .. } | PointerEventKind::Release { .. } => false,
        }
    }

    fn cursor(&self, _: WindowId) -> CursorShape {
        if self.app.face_drag.dragging() {
            return CursorShape::Grabbing;
        }
        self.app
            .laps_split
            .cursor()
            .unwrap_or_else(|| CursorShape::for_button(self.app.hovered_button_state()))
    }

    fn wait(&self, now: Instant) -> Option<Duration> {
        seeddesk_app_widgets::animation::next_frame([
            self.beat.wait(now),
            self.countdown_due
                .map(|due| due.saturating_duration_since(now)),
            self.app.name_wait(now),
            self.app.moved_wait(now),
        ])
    }
    fn poll(&mut self, desk: &mut Desk<Self>, now: Instant) {
        self.app.input_now = now;
        self.follow_the_clock(desk, now);
        self.app.flush_name_at(now);
        if self.app.expire_moved(now) {
            desk.redraw(self.window);
        }
        if self.app.clock_exit() {
            desk.close(self.window);
        }
    }
    fn close_requested(&mut self, desk: &mut Desk<Self>, window: WindowId) {
        self.app.input_now = desk.now();
        self.app.now = background::moment(desk.wall());
        if self.app.close_clock() {
            desk.close(window);
        } else {
            desk.redraw(window);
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
mod tests {
    use super::TICK;

    #[test]
    fn countdown_field_presses_silence_the_alarm_without_moving_focus_or_carets() {
        use crate::app::{Focus, Tab, Target};
        use seeddesk_app_window::shell::BTN_LEFT;
        use std::time::{Duration, UNIX_EPOCH};

        for target in [Target::NameField, Target::Field] {
            for focus in [None, Some(Focus::Name), Some(Focus::Length)] {
                let mut app = crate::fixture::app("hush-field-press");
                app.tab = Tab::Countdown;
                app.run_countdown(crate::format::MINUTE);
                crate::fixture::advance(&mut app, 60_000);
                let mut window = crate::fixture::window(app);
                window.app.focus = focus;
                window.app.name_field.set("Green tea");
                window.app.name_field.select_all();
                window.app.field.select_all();
                let name = (
                    window.app.name_field.caret(),
                    window.app.name_field.selection(),
                );
                let length = (window.app.field.caret(), window.app.field.selection());
                let layout = crate::layout::compute(&window.app);
                let setter = layout.setter().expect("countdown fields");
                let area = match target {
                    Target::NameField => setter.name_field(),
                    Target::Field => setter.words(crate::app::Focus::Length),
                    _ => unreachable!(),
                };
                let x = f64::from(area.x + 4);
                let y = f64::from(area.centre_y());
                assert_eq!(window.app.target_at(x, y), Some(target));
                window.move_to(x, y);
                crate::fixture::ring(&mut window.app);
                window.set_wall(UNIX_EPOCH + Duration::from_millis(60_250));
                window.press(BTN_LEFT);
                assert!(!crate::fixture::ringing(&mut window.app));
                assert_eq!(window.app.now, 60_250);
                window.release(BTN_LEFT);
                assert_eq!(window.app.focus, focus);
                assert_eq!(
                    (
                        window.app.name_field.caret(),
                        window.app.name_field.selection()
                    ),
                    name
                );
                assert_eq!(
                    (window.app.field.caret(), window.app.field.selection()),
                    length
                );
                assert!(window.app.countdown().is_ringing());
            }
        }
    }

    #[test]
    fn the_chime_button_keeps_its_press_and_release_while_the_alarm_rings() {
        let mut app = crate::fixture::app("hush-chime-window");
        app.tab = crate::app::Tab::Countdown;
        let mut window = crate::fixture::window(app);
        let chime = crate::layout::compute(&window.app).tabs.chime;
        window.hover(chime);
        crate::fixture::ring(&mut window.app);
        window.press(super::BTN_LEFT);
        assert!(crate::fixture::ringing(&mut window.app));
        assert!(!window.app.session.muted);
        window.release(super::BTN_LEFT);
        assert!(!crate::fixture::ringing(&mut window.app));
        assert!(window.app.session.muted);
    }

    #[test]
    fn clock_commands_use_the_time_they_are_invoked() {
        use seeddesk_app_window::shell::Application;
        use std::time::{Duration, UNIX_EPOCH};

        let mut window = crate::fixture::window(crate::fixture::app("command-time"));
        window.set_wall(UNIX_EPOCH + Duration::from_millis(1_000));
        assert!(window.with(|clock, desk| clock.command(desk, clock.window, 0)));
        assert!(window.app.session.stopwatch.is_running());
        window.set_wall(UNIX_EPOCH + Duration::from_millis(2_250));
        assert!(window.with(|clock, desk| clock.command(desk, clock.window, 1)));
        assert_eq!(window.app.session.stopwatch.laps, vec![1_250]);
        window.set_wall(UNIX_EPOCH + Duration::from_millis(3_000));
        assert!(window.with(|clock, desk| clock.command(desk, clock.window, 0)));
        assert!(!window.app.session.stopwatch.is_running());
        assert_eq!(window.app.session.stopwatch.elapsed_at(9_000), 2_000);
    }

    #[test]
    fn a_running_clock_is_drawn_ten_times_a_second() {
        assert_eq!(TICK, std::time::Duration::from_millis(100));
    }

    #[test]
    fn countdown_delay_adapts_for_long_short_amber_and_ringing_timers() {
        use super::countdown_delay;
        use crate::format::{MINUTE, SECOND};
        use crate::model::{Countdown, Session};
        use std::time::Duration;

        // Idle or held countdowns need no periodic wakeup.
        let mut session = Session::default();
        assert_eq!(countdown_delay(&session, 0), None);
        session.countdowns[0].countdown = Countdown::started(5 * MINUTE, 0);
        assert!(session.countdowns[0].countdown.hold(10 * SECOND));
        assert_eq!(countdown_delay(&session, 10 * SECOND), None);

        // Long 5-minute countdown wakes at whole-second digit transitions (1 Hz).
        session.countdowns[0].countdown = Countdown::started(5 * MINUTE, 0);
        assert_eq!(
            countdown_delay(&session, 1),
            Some(Duration::from_millis(1_000))
        );
        assert_eq!(
            countdown_delay(&session, 500),
            Some(Duration::from_millis(501))
        );

        // Approaching the 60 s amber transition wakes exactly at 60_000 ms remaining.
        assert_eq!(
            countdown_delay(&session, 5 * MINUTE - 60_500),
            Some(Duration::from_millis(500))
        );

        // Final 30 s and short <= 60 s countdowns wake at 10 Hz (`TICK`).
        assert_eq!(countdown_delay(&session, 5 * MINUTE - 25_000), Some(TICK));
        session.countdowns[0].countdown = Countdown::started(45 * SECOND, 0);
        assert_eq!(countdown_delay(&session, 1_000), Some(TICK));

        // Ringing overtime wakes at exact whole-second boundaries.
        session.settle(45 * SECOND);
        assert_eq!(
            countdown_delay(&session, 45 * SECOND + 350),
            Some(Duration::from_millis(650))
        );
    }

    #[test]
    fn copy_laps_puts_chronological_tsv_on_clipboard_with_fixed_decimal_mark() {
        use seeddesk_app_services::regional;
        use seeddesk_app_window::shell::test::CTRL_SHIFT;
        use seeddesk_app_window::shell::Keysym;

        let mut window = crate::fixture::window(crate::fixture::app("copy-laps-empty"));
        assert!(!window.app.command_table().get(313).unwrap().enabled);
        window.chord(CTRL_SHIFT, Keysym::c);
        assert_eq!(window.copied_text(), None);

        let mut app = crate::fixture::app("copy-laps-tsv");
        app.act(crate::app::Action::StartStop);
        for at in [4_250, 10_000, 11_050] {
            app.now = at;
            app.act(crate::app::Action::Lap);
        }
        let mut window = crate::fixture::window(app);
        assert!(window.app.command_table().get(313).unwrap().enabled);
        window.chord(CTRL_SHIFT, Keysym::c);
        assert_eq!(
            window.copied_text().as_deref(),
            Some(
                "Lap\tThis lap\tTotal\n\
                 1\t00:04.25\t00:04.25\n\
                 2\t00:05.75\t00:10.00\n\
                 3\t00:01.05\t00:11.05\n"
            )
        );
        assert_eq!(window.app.status().text, "Copied 3 laps.");

        // German locale localizes headings & confirmation while keeping `.` in timestamps.
        regional::with_preferences(&crate::fixture::german(), || {
            window.chord(CTRL_SHIFT, Keysym::c);
            assert_eq!(
                window.copied_text().as_deref(),
                Some(
                    "Runde\tDiese Runde\tGesamt\n\
                     1\t00:04.25\t00:04.25\n\
                     2\t00:05.75\t00:10.00\n\
                     3\t00:01.05\t00:11.05\n"
                )
            );
            assert_eq!(window.app.status().text, "3 Runden kopiert.");
        });
    }

    #[test]
    fn startup_state_round_trips_and_yields_to_explicit_activation() {
        use seeddesk_app_window::shell::Application;
        use serde_json::json;

        let mut window = crate::fixture::window(crate::fixture::app("startup-state-shell"));
        assert!(window.app().keeps_startup_state());
        assert_eq!(
            window.startup_state(window.window()),
            json!({"v": 1, "tab": "stopwatch"})
        );
        window.app_mut().app.show(crate::app::Tab::Countdown);
        let saved = window.startup_state(window.window());
        assert_eq!(saved, json!({"v": 1, "tab": "countdown"}));

        let mut restored = crate::fixture::window(crate::fixture::app("startup-state-restore"));
        restored.restore_startup_state(saved.clone());
        assert_eq!(restored.app.tab, crate::app::Tab::Countdown);
        assert_eq!(restored.startup_state(restored.window()), saved);

        // An explicit app_activation wins over a subsequent startup-state restore.
        let mut activated = crate::fixture::window(crate::fixture::app("startup-state-activated"));
        activated
            .app_mut()
            .app
            .activate_tab(crate::app::Tab::Stopwatch);
        activated.restore_startup_state(saved);
        assert_eq!(activated.app.tab, crate::app::Tab::Stopwatch);
    }
}

#[cfg(test)]
seeddesk_app_window::app_about_test!("icon.png");

#[cfg(test)]
mod startup_tests;
