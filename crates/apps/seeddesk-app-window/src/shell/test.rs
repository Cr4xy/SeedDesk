//! A window for an app's tests, run without a compositor.
//!
//! [`TestWindow`] opens an app's [`Application`] exactly as [`super::run`]
//! does — `make` builds it on the desk and its first window — and then plays
//! the compositor and the seat: it configures the window at the size it
//! asked for, gives it the keyboard, and hands it keys, presses, motion, the
//! wheel, focus, a resize, a new scale, a paste and a drop as a person would
//! make them. Every one of those goes through the shell's own routing: the
//! app's look before the fields, the text fields, then the app, the serials
//! a copy names, what is due to be drawn and how much of it. A test of a
//! window is then a test of the window a person uses, rather than of a model
//! of it beside the shell.
//!
//! After every event the window takes one turn of the loop: the text fields
//! and the clipboard move along, the app's [`Application::poll`] runs, and
//! every window that is due is painted into memory the test window keeps —
//! with exactly what changed since its last frame, as on a display — and
//! handed to [`crate::frame_png::keep`], so
//! `SEEDDESK_APP_FRAME_DIR=.artifacts/frames/<id> make -C apps/<id> unit` shows
//! every frame a test painted.
//!
//! # The clock
//!
//! The window's clock ([`Desk::now`]) stands still until the test moves it
//! with [`TestWindow::advance`], which wakes the app at every moment it and
//! the text fields asked to be woken at, in order, as an idle machine would.
//! A fade, a caret's blink, a double press or a deadline therefore happens
//! at exactly the moment the test names, however busy the machine running
//! it is. While the window is open, the toolkit's clock
//! ([`seeddesk_ui::clock::behaviour`]) tells the same moment on the test's
//! thread, unless the test installed a clock of its own first. Sources the app put on the loop ([`Desk::handle`]) are run only
//! when the test asks ([`TestWindow::dispatch`]), because a timer there
//! counts the machine's time, not the window's.
//!
//! # What it does not do
//!
//! There is no compositor, so [`Desk::connection`], [`Desk::queue`] and
//! [`Desk::surface`] answer nothing, no launch token is granted, the pointer
//! is never held still, and no frame is timed for a stall record. A window
//! that presents itself ([`super::Window::presented`]) is handed a
//! [`super::Target`] with no surface, and what it paints through
//! [`super::Target::paint`] is kept like any other frame.
//!
//! ```ignore
//! let mut window = TestWindow::open(this_application!(), Window::new("Todo", 640, 480), |_, _| app);
//! window.click(120.0, 40.0);
//! window.type_text("Milk");
//! window.key(Keysym::Return);
//! assert_eq!(window.app().items(), ["Milk"]);
//! ```

use std::cell::Cell;
use std::time::{Duration, Instant, SystemTime};

use calloop::EventLoop;
use seeddesk_app_ui::clipboard::{Clipboard, PasteFailure, TYPES};
use seeddesk_app_ui::stall::SeedDeskComponent;
use seeddesk_ui::appearance;
use smithay_client_toolkit::reexports::client::protocol::wl_pointer::AxisSource;
use smithay_client_toolkit::seat::keyboard::{KeyEvent, Keysym, Modifiers};
use smithay_client_toolkit::seat::pointer::{AxisScroll, PointerEventKind, BTN_LEFT};

use super::carry::{Drag, DragEnd, DropTaking, DropWish};
use super::{
    shortest, Application, Clock, Desk, DndAction, PointerEvent, Shell, Shown, Window, WindowId,
    MAXIMUM_SCALE,
};
use crate::field_input::Input;
use crate::frames::Damage;
use crate::geom::Rect;

pub const CTRL: Modifiers = held(true, false, false, false);
pub const SHIFT: Modifiers = held(false, false, true, false);
pub const ALT: Modifiers = held(false, true, false, false);
pub const LOGO: Modifiers = held(false, false, false, true);
pub const CTRL_SHIFT: Modifiers = held(true, false, true, false);
pub const NONE: Modifiers = held(false, false, false, false);

const fn held(ctrl: bool, alt: bool, shift: bool, logo: bool) -> Modifiers {
    Modifiers {
        ctrl,
        alt,
        shift,
        caps_lock: false,
        logo,
        num_lock: false,
    }
}

/// How far one detent of an ordinary wheel moves, in the units a seat
/// reports it in: fifteen degrees, and a hundred and twenty of the
/// high-resolution steps.
const DETENT_DEGREES: f64 = 15.0;
const DETENT_STEPS: i32 = 120;

/// The most times one [`TestWindow::advance`] wakes the app. An app that asks
/// to be woken again at once, every time, would otherwise never let the
/// clock reach where the test asked.
const MAXIMUM_WAKES: usize = 100_000;

/// The most turns a paste or a drop is given to arrive. Each turn moves a
/// pipe's worth, which is a megabyte; a test's paste is a few bytes.
const MAXIMUM_TRANSFER_TURNS: usize = 256;

/// Wait for parallel test child processes to exec and drop inherited pipe FDs.
const TRANSFER_PATIENCE: Duration = Duration::from_millis(250);

thread_local! {
    /// What this thread's test window has its clock at.
    static WINDOW_TIME: Cell<Option<Instant>> = const { Cell::new(None) };
}

/// Puts the toolkit's clock on this thread's test window until dropped. A field stamps its caret,
/// and a moved control its settling, by that clock, while the window decides by its own what they
/// look like now: two clocks would make the answer depend on how long the machine took.
struct ToolkitClock;

impl ToolkitClock {
    fn tell(now: Instant) -> Self {
        WINDOW_TIME.set(Some(now));
        seeddesk_ui::clock::install(seeddesk_ui::clock::Source {
            behaviour: || WINDOW_TIME.get().unwrap_or_else(Instant::now),
            measurement: Instant::now,
            measurement_wall: SystemTime::now,
        });
        Self
    }
}

impl Drop for ToolkitClock {
    fn drop(&mut self) {
        // The thread may be ending, its own values already gone.
        let _ = WINDOW_TIME.try_with(|time| time.set(None));
    }
}

/// A frame a test window painted, kept by the test: its pixels, four bytes
/// to a pixel as [`crate::canvas::Canvas`] paints them, row after row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Picture {
    pub pixels: Vec<u8>,
    /// The frame's size in buffer pixels.
    pub width: i32,
    pub height: i32,
    pub scale: i32,
}

impl Picture {
    /// The premultiplied `0xAARRGGBB` at `x`, `y` in buffer pixels, or
    /// nothing outside the frame.
    #[must_use]
    pub fn pixel(&self, x: i32, y: i32) -> Option<u32> {
        if x < 0 || y < 0 || x >= self.width || y >= self.height {
            return None;
        }
        let at = usize::try_from((y * self.width + x) * 4).ok()?;
        let bytes = self.pixels.get(at..at + 4)?;
        Some(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Logical-pixel lookup returning the top-left buffer pixel for (x, y); panics outside the
    /// frame.
    #[must_use]
    pub fn at(&self, x: i32, y: i32) -> u32 {
        self.pixel(x * self.scale, y * self.scale)
            .unwrap_or_else(|| {
                panic!(
                    "{x}, {y} is outside the {}x{} window",
                    self.width / self.scale,
                    self.height / self.scale
                )
            })
    }

    #[must_use]
    pub fn middle_of(&self, area: Rect) -> u32 {
        self.at(area.centre_x(), area.centre_y())
    }

    fn pixels_of(&self, area: Rect) -> impl Iterator<Item = u32> + '_ {
        let scale = self.scale;
        (area.y * scale..area.bottom() * scale).flat_map(move |y| {
            (area.x * scale..area.right() * scale).filter_map(move |x| self.pixel(x, y))
        })
    }

    /// Whether any buffer pixel of `area`, in logical pixels, is `colour`:
    /// how a mark drawn out of coverage rather than out of boxes is looked
    /// for.
    #[must_use]
    pub fn holds(&self, area: Rect, colour: u32) -> bool {
        self.pixels_of(area).any(|pixel| pixel == colour)
    }

    #[must_use]
    pub fn is_all(&self, area: Rect, colour: u32) -> bool {
        self.pixels_of(area).all(|pixel| pixel == colour)
    }

    #[must_use]
    pub fn count(&self, area: Rect, colour: u32) -> usize {
        self.pixels_of(area)
            .filter(|pixel| *pixel == colour)
            .count()
    }

    #[must_use]
    pub fn count_other_than(&self, area: Rect, colour: u32) -> usize {
        self.pixels_of(area)
            .filter(|pixel| *pixel != colour)
            .count()
    }

    #[must_use]
    pub fn colours(&self, area: Rect) -> std::collections::BTreeSet<u32> {
        self.pixels_of(area).collect()
    }
}

/// Response to one app call; `picture`, when present, is PNG-encoded bytes.
#[derive(Clone, Debug, PartialEq)]
pub struct CallAnswer {
    pub reply: seeddesk_ui::app_calls::Reply,
    pub picture: Option<Vec<u8>>,
}

pub struct TestWindow<A: Application> {
    pub(super) shell: Shell<A>,
    /// The query of the latest app call made.
    next_call: u32,
    pub(super) sources: EventLoop<'static, Shell<A>>,
    /// The window pointer events and resizes go to.
    target: WindowId,
    pointer: Option<(WindowId, (f64, f64))>,
    buttons: Vec<u32>,
    serial: u32,
    /// The window a drag from elsewhere is over.
    dragging_over: Option<WindowId>,
    /// The moment the window opened, from which an input event's time is
    /// counted.
    opened: Instant,
    reader: Option<crate::accessibility::Session>,
    described: u64,
    /// When true, paced frames stay pending until released with
    /// [`TestWindow::hold_frames`], as while the compositor waits for vblank.
    hold_frames: bool,
    /// Last, so that what the app does as it is dropped still reads the window's clock.
    _toolkit_clock: ToolkitClock,
}

impl<A: Application> TestWindow<A> {
    /// Opens `first` without a compositor at its requested size, scale 1, keyboard-focused, with
    /// its first frame painted (`component` via `seeddesk_app_ui::this_application!()`). Panics if
    /// the event loop poller or appearance reader fails to initialize.
    pub fn open(
        component: SeedDeskComponent,
        first: Window,
        make: impl FnOnce(&mut Desk<A>, WindowId) -> A,
    ) -> Self {
        let sources: EventLoop<'static, Shell<A>> =
            EventLoop::try_new().expect("a poller for the test window's loop");
        let opened = Instant::now();
        let toolkit_clock = ToolkitClock::tell(opened);
        // Keep thread's pre-test appearance because reading the empty store overwrites it.
        let chosen = appearance::current();
        let appearance = appearance::Client::new(appearance::Store::new(
            crate::test_scratch_root("test-window").join("no-appearance"),
        ))
        .expect("the test window's appearance");
        appearance::adopt(chosen);
        let mut desk = Desk::new(
            None,
            sources.handle(),
            component,
            Clock::Stepped {
                now: opened,
                wall: SystemTime::UNIX_EPOCH,
            },
            appearance,
            Input::new(Clipboard::in_process()),
            super::carry::Carry::on_bench(),
        );
        desk.text_input_peer = Some(seeddesk_app_ui::text_input::ProtocolState::default());
        let window = desk
            .open(first)
            .expect("a test window always opens its first window");
        let app = make(&mut desk, window);
        let mut test = Self {
            shell: Shell { app, desk },
            next_call: 0,
            sources,
            target: window,
            pointer: None,
            buttons: Vec::new(),
            serial: 0,
            dragging_over: None,
            opened,
            reader: None,
            described: 0,
            hold_frames: false,
            _toolkit_clock: toolkit_clock,
        };
        let shell = &mut test.shell;
        if shell.app.pointer_added(&mut shell.desk) {
            shell.desk.redraw_all();
        }
        let size = shell.desk.size(window);
        test.configure(window, size);
        test.shell.keyboard_entered(window, true);
        test.turn();
        test
    }

    pub const fn app(&self) -> &A {
        &self.shell.app
    }

    /// The app, to change it as a test sets a scene. What changes on screen
    /// is said through [`TestWindow::desk`], or follows the next event.
    pub fn app_mut(&mut self) -> &mut A {
        &mut self.shell.app
    }

    pub const fn desk(&self) -> &Desk<A> {
        &self.shell.desk
    }

    pub fn with<R>(&mut self, change: impl FnOnce(&mut A, &mut Desk<A>) -> R) -> R {
        let Shell { app, desk } = &mut self.shell;
        let answer = change(app, desk);
        self.turn();
        answer
    }

    /// The window opened first, which pointer events go to until
    /// [`TestWindow::point_into`] names another.
    #[must_use]
    pub fn window(&self) -> WindowId {
        self.target
    }

    /// Send pointer events, resizes and new scales to `window`, one of the
    /// app's own ([`Desk::open`]).
    pub fn point_into(&mut self, window: WindowId) -> &mut Self {
        self.target = window;
        self
    }

    #[must_use]
    pub fn is_open(&self, window: WindowId) -> bool {
        self.shell
            .desk
            .state(window)
            .is_some_and(|state| !state.closing)
    }

    /// One turn of the loop with no event: frames shown, the text fields and
    /// the clipboard moved along, [`Application::poll`], windows closed, and
    /// every window due painted.
    pub fn turn(&mut self) -> &mut Self {
        self.show_pending_frames();
        self.answer_presses();
        let shell = &mut self.shell;
        shell.follow_appearance(shell.may_draw());
        shell.adopt_refresh();
        let closed = shell.settle();
        if !closed {
            // Where the real loop describes its windows: after the turn's
            // work, before the frame that shows it.
            if let Some(reader) = &self.reader {
                self.described += u64::from(super::accessibility::refresh(shell, reader));
            }
            shell.draw_due();
        }
        self
    }

    /// Enables a simulated screen reader so every turn refreshes accessibility before drawing; off
    /// by default so accessibility cost stays out of default test/workload counts.
    pub fn screen_reader(&mut self) -> &mut Self {
        let reader = crate::accessibility::Session::detached();
        reader.set_wanted(true);
        self.reader = Some(reader);
        self.turn()
    }

    #[must_use]
    pub fn described(&self) -> u64 {
        self.described
    }

    /// Hold paced frame callbacks until called again with `false`, as while
    /// the compositor has not yet shown the window's previous frame.
    pub fn hold_frames(&mut self, hold: bool) -> &mut Self {
        self.hold_frames = hold;
        self
    }

    /// The latest context request consumed by the deterministic protocol peer.
    pub fn text_input_context(&self) -> Option<&seeddesk_ui::composition::Context> {
        self.shell.desk.text_input_peer.as_ref()?.context()
    }
    pub fn text_input_serial(&self) -> u32 {
        self.shell.desk.text_input_peer.as_ref().unwrap().serial()
    }
    pub fn text_input_preedit(&mut self, text: &str, begin: i32, end: i32) -> &mut Self {
        self.shell.desk.text_input_peer.as_mut().unwrap().preedit(
            Some(text.to_owned()),
            begin,
            end,
        );
        self
    }
    pub fn text_input_commit(&mut self, text: &str) -> &mut Self {
        self.shell
            .desk
            .text_input_peer
            .as_mut()
            .unwrap()
            .commit(Some(text.to_owned()));
        self
    }
    pub fn text_input_delete(&mut self, before: u32, after: u32) -> &mut Self {
        self.shell
            .desk
            .text_input_peer
            .as_mut()
            .unwrap()
            .delete(before, after);
        self
    }
    pub fn text_input_done(&mut self, serial: u32) -> &mut Self {
        self.text_input_done_in_dispatch(serial);
        self.turn()
    }
    /// Complete a protocol batch without settling a separate loop turn; the
    /// next injected key belongs to the same server dispatch/flush.
    pub fn text_input_done_in_dispatch(&mut self, serial: u32) -> &mut Self {
        let done = self
            .shell
            .desk
            .text_input_peer
            .as_mut()
            .unwrap()
            .done(serial);
        if let Some(transaction) = done {
            if let Some(window) = self.shell.desk.focus {
                self.shell.composition_arrived(window, transaction);
            }
        }
        self
    }
    pub fn text_input_leave(&mut self) -> &mut Self {
        if let Some(window) = self.shell.desk.focus {
            self.shell.cancel_text_input(window);
        }
        self.turn()
    }

    /// Run the sources the app put on the loop — its channels, a worker's
    /// answers, a descriptor — that are ready now, then take a turn. A timer
    /// there counts the machine's time; one due by it runs too.
    pub fn dispatch(&mut self) -> &mut Self {
        self.sources
            .dispatch(Some(Duration::ZERO), &mut self.shell)
            .expect("the test window's loop");
        self.turn()
    }

    /// Advances the virtual clock by `by`, waking the app at each requested intermediate deadline
    /// (animations, caret blink) and once at the end; panics if immediate re-wakeups exceed
    /// `MAXIMUM_WAKES`.
    pub fn advance(&mut self, by: Duration) -> &mut Self {
        let end = self.shell.desk.now() + by;
        for _ in 0..MAXIMUM_WAKES {
            self.shell.adopt_refresh();
            let now = self.shell.desk.now();
            let wait = shortest([
                self.shell.desk.input.wait_at(now),
                self.shell.app.wait(now),
                crate::motion::wait(now),
                self.shell
                    .desk
                    .windows
                    .iter()
                    .filter_map(|state| state.drawing_wait(now))
                    .min(),
                shortest(
                    self.shell
                        .desk
                        .windows
                        .iter()
                        .map(|state| state.commands.wait(now)),
                ),
            ]);
            let next = wait.map_or(end, |wait| (now + wait).min(end));
            // Asked to be woken now, and woken now already: the moment moves
            // on by the least the clock can, so the app sees time pass.
            let next = if next <= now && now < end {
                (now + Duration::from_nanos(1)).min(end)
            } else {
                next
            };
            self.move_clock(next);
            self.turn();
            if next >= end {
                return self;
            }
        }
        panic!("the app kept asking to be woken at once, and the clock never reached the end");
    }

    #[must_use]
    pub fn now(&self) -> Instant {
        self.shell.desk.now()
    }

    /// The time of day the window's clock is at ([`Desk::wall`]): the very
    /// start of 1970 when a window opens, so that a moment a test names is
    /// a plain number of seconds, until [`TestWindow::set_wall`] says another.
    #[must_use]
    pub fn wall(&self) -> SystemTime {
        self.shell.desk.wall()
    }

    /// Set the time of day the window's clock is at now, without moving the
    /// clock itself: what a test whose app reads the calendar starts from.
    pub fn set_wall(&mut self, wall: SystemTime) -> &mut Self {
        let now = self.shell.desk.now();
        self.shell.desk.clock = Clock::Stepped { now, wall };
        self
    }

    fn move_clock(&mut self, next: Instant) {
        let now = self.shell.desk.now();
        let wall = self.shell.desk.wall() + next.saturating_duration_since(now);
        self.shell.desk.clock = Clock::Stepped { now: next, wall };
        WINDOW_TIME.set(Some(next));
    }

    /// The compositor makes the window `width` by `height` logical pixels.
    pub fn resize(&mut self, width: i32, height: i32) -> &mut Self {
        self.configure(self.target, (width, height));
        self.turn()
    }

    /// The compositor configures the window again at the size it has, as it
    /// does when the window gains or loses the keyboard or changes some other
    /// state that leaves its size alone.
    pub fn reconfigure(&mut self) -> &mut Self {
        let window = self.target;
        let size = self.shell.desk.size(window);
        self.configure(window, size);
        self.turn()
    }

    #[must_use]
    pub fn maximized(&self) -> bool {
        self.shell.desk.maximized(self.target)
    }

    pub fn set_maximized_state(&mut self, maximized: bool) -> &mut Self {
        if let Some(state) = self.shell.desk.state_mut(self.target) {
            state.maximized = maximized;
        }
        self.turn()
    }

    /// Every maximize/unmaximize request made for the target window, including
    /// an initially maximized window specification.
    #[must_use]
    pub fn maximize_requests(&self) -> &[bool] {
        match self.shell.desk.state(self.target).map(|state| &state.shown) {
            Some(Shown::Kept(kept)) => &kept.maximize_requests,
            _ => &[],
        }
    }

    /// The window moves to a display refreshing at `millihertz` thousandths
    /// of a hertz (60 Hz is 60 000), or to one that reports no rate.
    pub fn set_refresh(&mut self, millihertz: Option<u32>) -> &mut Self {
        let window = self.target;
        if let Some(Shown::Kept(kept)) = self
            .shell
            .desk
            .state_mut(window)
            .map(|state| &mut state.shown)
        {
            kept.refresh_millihertz = millihertz;
        }
        self.turn()
    }

    pub fn set_scale(&mut self, scale: i32) -> &mut Self {
        let scale = scale.clamp(1, MAXIMUM_SCALE);
        let window = self.target;
        let shell = &mut self.shell;
        let now = shell.desk.now();
        if let Some(state) = shell.desk.state_mut(window) {
            if state.scale != scale {
                state.scale = scale;
                state.acquisition_changed();
                state.retry_drawing(now);
                shell.app.scale_changed(&mut shell.desk, window, scale);
                shell.desk.redraw(window);
            }
        }
        self.turn()
    }

    /// A completed regional read uses the live shell's relayout and redraw path.
    pub fn regional_changed(&mut self, changed: bool) -> &mut Self {
        self.shell.regional_changed(changed);
        self.turn()
    }

    /// Applies `snapshot`, notifies `appearance_changed`, and redraws all windows; unlike a live
    /// display (which uses machine time), `TestWindow` does not hold back presses while layout
    /// settles.
    pub fn change_appearance(&mut self, snapshot: appearance::Snapshot) -> &mut Self {
        let before = appearance::current().preferences;
        let after = &snapshot.preferences;
        let layout_changed = before.interface_font != after.interface_font
            || before.monospace_font != after.monospace_font
            || before.text_size != after.text_size;
        appearance::adopt(snapshot);
        let shell = &mut self.shell;
        shell
            .app
            .appearance_changed(&mut shell.desk, layout_changed);
        shell.desk.redraw_all();
        self.turn()
    }

    /// Inject allocation refusal for the kept-frame renderer, without exhausting memory.
    pub fn refuse_frame_allocations(&mut self, refuse: bool) -> &mut Self {
        if let Some(super::WindowState {
            shown: super::Shown::Kept(kept),
            ..
        }) = self.shell.desk.state_mut(self.target)
        {
            kept.refuse_allocations = refuse;
        }
        self
    }
    /// The token of the other launch's content the window shows
    /// ([`Desk::show_hosted_content`](super::Desk::show_hosted_content)).
    #[must_use]
    pub fn hosted_content(&self) -> Option<&str> {
        self.shell
            .desk
            .state(self.target)?
            .hosted_content
            .as_deref()
    }
    pub fn drawing_refused(&self) -> bool {
        self.shell
            .desk
            .state(self.target)
            .is_some_and(|state| state.refused.is_some())
    }
    pub fn frame_allocation_attempts(&self) -> &[usize] {
        match &self
            .shell
            .desk
            .state(self.target)
            .expect("open window")
            .shown
        {
            super::Shown::Kept(kept) => &kept.allocation_attempts,
            _ => &[],
        }
    }
    pub fn drawing_notifications(&self) -> &[crate::notifications::Notification] {
        match &self
            .shell
            .desk
            .state(self.target)
            .expect("open window")
            .shown
        {
            super::Shown::Kept(kept) => &kept.notifications,
            _ => &[],
        }
    }

    pub fn ask_to_close(&mut self) -> &mut Self {
        self.ask_to_close_in_dispatch();
        self.turn()
    }

    /// Dispatch a close request without polling the app. A test can inspect
    /// the pending close and finish a writer before the next [`Self::turn`].
    pub fn ask_to_close_in_dispatch(&mut self) -> &mut Self {
        let window = self.target;
        self.shell.close_request(window);
        self
    }

    pub fn focus(&mut self, focused: bool) -> &mut Self {
        let window = self.target;
        if focused {
            if let Some(other) = self.shell.desk.focus.filter(|other| *other != window) {
                self.shell.keyboard_entered(other, false);
            }
        } else {
            self.shell.desk.modifiers = Modifiers::default();
        }
        if focused != (self.shell.desk.focus == Some(window)) {
            self.shell.keyboard_entered(window, focused);
        }
        self.turn()
    }

    #[must_use]
    pub fn title(&self) -> &str {
        self.shell.desk.title(self.target).unwrap_or_default()
    }

    #[must_use]
    pub fn declares_host_card(&self) -> bool {
        self.shell.desk.submitted_host_card(self.target).is_some()
    }

    #[must_use]
    pub fn shows_sensitive_input(&self) -> bool {
        self.shell
            .desk
            .state(self.target)
            .is_some_and(|state| state.sensitive_input)
    }

    #[must_use]
    pub const fn cursor(&self) -> super::CursorShape {
        self.shell.desk.cursor_shape()
    }

    /// What **Point at...** reads at `x`, `y`, as the JSON it is sent as.
    #[must_use]
    pub fn inspect(&mut self, x: f64, y: f64) -> Option<serde_json::Value> {
        let window = self.target;
        let Shell { app, desk } = &mut self.shell;
        if let Some(state) = desk.windows.iter().find(|state| state.id == window) {
            return crate::commands::inventory::inspect_window(
                app,
                desk,
                window,
                &state.commands,
                state.size,
                x,
                y,
            );
        }
        app.inspect(desk, window, x, y)
            .map(|answer| serde_json::to_value(answer).expect("an inspection answer as JSON"))
    }

    /// The data the app keeps with `window` when the person saves it to start
    /// automatically, exactly as the shell sends it to the desktop: nothing
    /// when the app keeps none or more than one window may keep.
    pub fn startup_state(&self, window: WindowId) -> serde_json::Value {
        super::startup_state::bounded_state(self.shell.app.startup_state(window))
    }

    /// Give the first window the data kept with its saved window, as a launch
    /// SeedDesk started for it is given, and turn the loop.
    pub fn restore_startup_state(&mut self, state: serde_json::Value) {
        let window = self
            .shell
            .desk
            .windows
            .first()
            .map(|open| open.id)
            .expect("a test window has a first window");
        self.shell
            .startup_message(super::startup_state::Message::Restored { window, state });
        self.turn();
    }

    /// Issues an app call and turns the loop; returns `None` when the app postpones its reply
    /// (collect later via `TestWindow::answered_call`).
    pub fn app_call(&mut self, request: &seeddesk_ui::app_calls::Request) -> Option<CallAnswer> {
        self.next_call = self.next_call.wrapping_add(1).max(1);
        let query = self.next_call;
        let encoded = serde_json::to_string(request).expect("an app call as JSON");
        self.shell.app_call(self.target, query, &encoded);
        self.turn();
        self.take_call(query)
    }

    /// Make one app call that passes `files`, each with the name and size
    /// it arrives under, as the compositor hands them to the window before
    /// the call, and turn the loop.
    pub fn app_call_with_files(
        &mut self,
        request: &seeddesk_ui::app_calls::Request,
        files: Vec<(std::fs::File, &str, u64)>,
    ) -> Option<CallAnswer> {
        self.next_call = self.next_call.wrapping_add(1).max(1);
        let query = self.next_call;
        let encoded = serde_json::to_string(request).expect("an app call as JSON");
        let files = files
            .into_iter()
            .enumerate()
            .map(|(index, (file, name, size))| crate::app_calls::PassedFile {
                index: index as u32,
                file,
                size,
                name: name.to_owned(),
            })
            .collect();
        self.shell
            .app_call_with_files(self.target, query, &encoded, files);
        self.turn();
        self.take_call(query)
    }

    pub fn answered_call(&mut self) -> Option<CallAnswer> {
        self.turn();
        self.take_call(self.next_call)
    }

    fn take_call(&mut self, query: u32) -> Option<CallAnswer> {
        let state = self.shell.desk.state_mut(self.target)?;
        let super::Shown::Kept(kept) = &mut state.shown else {
            return None;
        };
        let at = kept
            .answered_calls
            .iter()
            .position(|(answered, _, _)| *answered == query)?;
        let (_, reply, picture) = kept.answered_calls.remove(at);
        Some(CallAnswer { reply, picture })
    }

    #[must_use]
    pub fn frame(&self) -> Picture {
        let state = self
            .shell
            .desk
            .state(self.target)
            .expect("the window has closed");
        let Shown::Kept(kept) = &state.shown else {
            unreachable!("a test window keeps its frames");
        };
        let (width, height) = state.pixels();
        Picture {
            pixels: kept.frames.slot(0).cloned().unwrap_or_default(),
            width,
            height,
            scale: state.scale,
        }
    }

    #[must_use]
    pub fn painted(&self) -> u64 {
        match self.shell.desk.state(self.target).map(|state| &state.shown) {
            Some(Shown::Kept(kept)) => kept.painted,
            _ => 0,
        }
    }

    /// What the window's last frame repainted, in its logical pixels.
    #[must_use]
    pub fn repainted(&self) -> Damage {
        match self.shell.desk.state(self.target).map(|state| &state.shown) {
            Some(Shown::Kept(kept)) => kept.repainted,
            _ => Damage::Nothing,
        }
    }

    /// The window painted again whole now, whatever was due: what a test
    /// that set a scene through the app looks at.
    pub fn repaint(&mut self) -> Picture {
        self.shell.desk.redraw(self.target);
        self.turn();
        self.frame()
    }

    #[must_use]
    pub fn is_due(&self) -> bool {
        self.shell
            .desk
            .state(self.target)
            .is_some_and(|state| state.due.frame())
    }

    /// What of the window has changed since it was last painted, in its
    /// logical pixels: what its next frame repaints.
    #[must_use]
    pub fn stale(&self) -> Damage {
        let Some(state) = self.shell.desk.state(self.target) else {
            return Damage::Nothing;
        };
        if !state.due.frame() {
            return Damage::Nothing;
        }
        match &state.shown {
            Shown::Kept(kept) => kept.frames.stale(0),
            Shown::Surface(_) | Shown::X11(_) => Damage::Everything,
        }
    }

    pub fn type_text(&mut self, text: &str) -> &mut Self {
        for character in text.chars() {
            let keysym = Keysym::from_char(character);
            self.stroke(keysym, Some(character.to_string()), Modifiers::default());
        }
        self
    }

    pub fn key(&mut self, keysym: Keysym) -> &mut Self {
        self.chord(Modifiers::default(), keysym)
    }

    pub fn press_key(&mut self, key: crate::keys::Key) -> &mut Self {
        self.key(Keysym::new(key.keysym(None)))
    }

    pub fn chord(&mut self, held: Modifiers, keysym: Keysym) -> &mut Self {
        let text = typed_by(keysym, held);
        self.stroke(keysym, text, held)
    }

    /// Inject a decoded seat key through the production field/command/app
    /// routing. The caller supplies its modifiers, repeat and layout instead
    /// of relying on the host's keyboard or a synthesized keysym.
    pub fn seat_key(
        &mut self,
        event: &KeyEvent,
        modifiers: Modifiers,
        layout: u32,
        down: bool,
        repeated: bool,
    ) -> &mut Self {
        if self.shell.desk.focus.is_none() {
            return self;
        }
        self.shell.desk.modifiers = modifiers;
        self.shell.desk.serial = event.time;
        self.shell.desk.pressed = event.time;
        self.shell.desk.input.clipboard.serial(event.time);
        if self
            .shell
            .app
            .modifiers_changed(&mut self.shell.desk, modifiers, layout)
        {
            self.shell.desk.redraw_all();
        }
        if down {
            self.shell.key_pressed(event, repeated);
        } else {
            self.shell.key_released(event);
        }
        self.turn()
    }

    pub fn key_down(&mut self, keysym: Keysym) -> &mut Self {
        let event = self.key_event(keysym, typed_by(keysym, self.shell.desk.modifiers));
        self.shell.key_pressed(&event, false);
        self.turn()
    }

    pub fn key_up(&mut self, keysym: Keysym) -> &mut Self {
        let event = self.key_event(keysym, None);
        self.shell.key_released(&event);
        self.turn()
    }

    pub fn hold(&mut self, held: Modifiers) -> &mut Self {
        self.set_modifiers(held);
        self.turn()
    }

    fn stroke(&mut self, keysym: Keysym, text: Option<String>, held: Modifiers) -> &mut Self {
        // A compositor sends keys only to the window that has the keyboard.
        if self.shell.desk.focus.is_none() {
            return self;
        }
        let before = self.shell.desk.modifiers;
        if !same(before, held) {
            self.set_modifiers(held);
        }
        let event = self.key_event(keysym, text);
        self.shell.key_pressed(&event, false);
        self.turn();
        self.shell.key_released(&event);
        if !same(before, held) {
            self.set_modifiers(before);
        }
        self.turn()
    }

    fn key_event(&mut self, keysym: Keysym, utf8: Option<String>) -> KeyEvent {
        let serial = self.next_serial();
        self.shell.desk.serial = serial;
        self.shell.desk.pressed = serial;
        self.shell.desk.input.clipboard.serial(serial);
        KeyEvent {
            time: self.time(),
            raw_code: keysym.raw(),
            keysym,
            utf8,
        }
    }

    fn set_modifiers(&mut self, held: Modifiers) {
        let shell = &mut self.shell;
        shell.desk.modifiers = held;
        if shell.app.modifiers_changed(&mut shell.desk, held, 0) {
            shell.desk.redraw_all();
        }
    }

    /// Move the pointer to `x`, `y` in the window, entering it first when it
    /// was elsewhere.
    pub fn move_to(&mut self, x: f64, y: f64) -> &mut Self {
        let window = self.target;
        let kind = match self.pointer {
            Some((over, _)) if over == window => PointerEventKind::Motion { time: self.time() },
            _ => {
                if let Some((over, at)) = self.pointer.take() {
                    self.pointer_event(over, at, PointerEventKind::Leave { serial: 0 });
                }
                PointerEventKind::Enter {
                    serial: self.next_serial(),
                }
            }
        };
        self.pointer = Some((window, (x, y)));
        self.pointer_event(window, (x, y), kind);
        self.turn()
    }

    /// What the desktop says from now on of every press the app asks about
    /// ([`Desk::ask_press_origin`]). A test window's presses are the person's
    /// until told otherwise.
    pub fn presses_are(&mut self, made_by: super::PressesAre) -> &mut Self {
        self.shell.desk.kept_presses.made_by = made_by;
        self.turn()
    }

    fn answer_presses(&mut self) {
        let Some(persons) = self.shell.desk.kept_presses.made_by.answer() else {
            return;
        };
        for (window, serial) in std::mem::take(&mut self.shell.desk.kept_presses.asked) {
            self.shell.press_answered(window, serial, persons);
        }
    }

    /// Inject surface-owned touch through the same route as native wl_touch.
    pub fn touch(&mut self, event: super::Touch) -> &mut Self {
        self.shell.touch_arrived(Some(self.target), event);
        self.turn()
    }

    /// Inject a frame-coalesced pen event, including its source axes.
    pub fn tablet_tool(&mut self, event: super::TabletToolEvent) -> &mut Self {
        self.shell.tablet_arrived(self.target, event);
        self.turn()
    }

    /// The seat loses its mouse, as when one is unplugged mid-gesture: what
    /// the shell does once the compositor's pointer capability is gone.
    pub fn remove_pointer(&mut self) -> &mut Self {
        self.pointer = None;
        self.buttons.clear();
        self.shell.mouse_lost();
        self.turn()
    }

    pub fn leave(&mut self) -> &mut Self {
        if let Some((over, at)) = self.pointer.take() {
            let serial = self.next_serial();
            self.pointer_event(over, at, PointerEventKind::Leave { serial });
        }
        self.turn()
    }

    pub fn press(&mut self, button: u32) -> &mut Self {
        let (window, at) = self.pointed();
        let serial = self.next_serial();
        self.buttons.push(button);
        let time = self.time();
        self.pointer_event(
            window,
            at,
            PointerEventKind::Press {
                time,
                button,
                serial,
            },
        );
        self.turn()
    }

    pub fn release(&mut self, button: u32) -> &mut Self {
        let (window, at) = self.pointed();
        let serial = self.next_serial();
        self.buttons.retain(|held| *held != button);
        let time = self.time();
        self.pointer_event(
            window,
            at,
            PointerEventKind::Release {
                time,
                button,
                serial,
            },
        );
        self.turn()
    }

    pub fn click(&mut self, x: f64, y: f64) -> &mut Self {
        self.move_to(x, y).press(BTN_LEFT).release(BTN_LEFT)
    }

    pub fn click_in(&mut self, area: Rect) -> &mut Self {
        let (x, y) = middle(area);
        self.click(x, y)
    }

    pub fn hover(&mut self, area: Rect) -> &mut Self {
        let (x, y) = middle(area);
        self.move_to(x, y)
    }

    /// Two clicks at `x`, `y` at one moment, which a window reads as a
    /// double press.
    pub fn double_click(&mut self, x: f64, y: f64) -> &mut Self {
        self.click(x, y).click(x, y)
    }

    pub fn drag(&mut self, from: (f64, f64), to: (f64, f64), steps: u32) -> &mut Self {
        self.move_to(from.0, from.1).press(BTN_LEFT);
        let steps = steps.max(1);
        for step in 1..=steps {
            let along = f64::from(step) / f64::from(steps);
            self.move_to(
                from.0 + (to.0 - from.0) * along,
                from.1 + (to.1 - from.1) * along,
            );
        }
        self.release(BTN_LEFT)
    }

    /// Turn the wheel `detents` notches where the pointer is: down, or to
    /// the right with `sideways`, for a positive number.
    pub fn wheel(&mut self, detents: i32, sideways: bool) -> &mut Self {
        let turned = AxisScroll {
            absolute: f64::from(detents) * DETENT_DEGREES,
            discrete: detents,
            value120: detents * DETENT_STEPS,
            relative_direction: None,
            stop: false,
        };
        self.axis(turned, sideways, AxisSource::Wheel)
    }

    /// Scroll `pixels` on a touchpad where the pointer is: down, or to the
    /// right with `sideways`, for a positive number.
    pub fn swipe(&mut self, pixels: f64, sideways: bool) -> &mut Self {
        let moved = AxisScroll {
            absolute: pixels,
            discrete: 0,
            value120: 0,
            relative_direction: None,
            stop: false,
        };
        self.axis(moved, sideways, AxisSource::Finger)
    }

    fn axis(&mut self, turned: AxisScroll, sideways: bool, source: AxisSource) -> &mut Self {
        let (window, at) = self.pointed();
        let still = AxisScroll::default();
        let (horizontal, vertical) = if sideways {
            (turned, still)
        } else {
            (still, turned)
        };
        let time = self.time();
        self.pointer_event(
            window,
            at,
            PointerEventKind::Axis {
                time,
                horizontal,
                vertical,
                source: Some(source),
            },
        );
        self.turn()
    }

    fn pointed(&mut self) -> (WindowId, (f64, f64)) {
        if self.pointer.is_none() {
            self.move_to(0.0, 0.0);
        }
        self.pointer.unwrap_or((self.target, (0.0, 0.0)))
    }

    fn pointer_event(&mut self, window: WindowId, at: (f64, f64), kind: PointerEventKind) {
        let event = PointerEvent { position: at, kind };
        self.shell.pointer_arrived(window, &event);
    }

    /// Reports whether a press at `(x, y)` (with `alt` held if set) would start selecting
    /// unoccluded `shown_text`—requiring it to be outside controls unless `alt` is true.
    #[must_use]
    pub fn selects_text_at(&self, x: f64, y: f64, alt: bool) -> bool {
        self.shell.desk.state(self.target).is_some_and(|state| {
            let scale = state.scale.max(1) as f32;
            seeddesk_ui::shown_text::TextSelection::takes_press(
                &state.text.shown,
                x as f32 * scale,
                y as f32 * scale,
                alt,
            )
        })
    }

    /// The lines of text the window shows as its record has them, for a test
    /// to say what it found: each one's text and where it can be seen, in
    /// buffer pixels.
    #[must_use]
    pub fn shown_lines(&self) -> Vec<(String, seeddesk_ui::shown_text::Area)> {
        self.shell
            .desk
            .state(self.target)
            .map(|state| {
                state
                    .text
                    .shown
                    .lines()
                    .iter()
                    .map(|line| (line.text[line.span()].to_owned(), line.bounds()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// What the window's record says stands at `x`, `y`, in drawing order
    /// ([`seeddesk_ui::shown_text::ShownText::stack_at`]).
    #[must_use]
    pub fn stack_at(&self, x: f64, y: f64) -> Vec<String> {
        self.shell
            .desk
            .state(self.target)
            .map(|state| {
                let scale = state.scale.max(1) as f32;
                state
                    .text
                    .shown
                    .stack_at(x as f32 * scale, y as f32 * scale)
            })
            .unwrap_or_default()
    }

    /// What the window's own copy put on the clipboard as text, if it holds
    /// text.
    #[must_use]
    pub fn copied_text(&self) -> Option<String> {
        let clipboard = &self.shell.desk.input.clipboard;
        TYPES
            .iter()
            .find_map(|format| clipboard.held(format))
            .and_then(|bytes| String::from_utf8(bytes.to_vec()).ok())
    }

    /// What the clipboard holds in `format`, the window's own copy or
    /// another program's.
    #[must_use]
    pub fn copied(&self, format: &str) -> Option<Vec<u8>> {
        self.shell
            .desk
            .input
            .clipboard
            .held(format)
            .map(|bytes| bytes.to_vec())
    }

    pub fn put_text_on_clipboard(&mut self, text: &str) -> &mut Self {
        let payloads = TYPES
            .iter()
            .map(|format| ((*format).to_owned(), text.as_bytes().to_vec()))
            .collect();
        self.put_on_clipboard(payloads)
    }

    pub fn put_on_clipboard(&mut self, payloads: Vec<(String, Vec<u8>)>) -> &mut Self {
        self.shell.desk.input.clipboard.hold(payloads);
        self
    }

    /// Runs loop turns while waiting on transfer pipes until all pending pastes complete; panics if
    /// transfers exceed `MAXIMUM_TRANSFER_TURNS`.
    pub fn settle_transfers(&mut self) -> &mut Self {
        for _ in 0..MAXIMUM_TRANSFER_TURNS {
            if !self.shell.desk.input.clipboard.busy() {
                return self;
            }
            self.turn();
            self.await_transfer_pipes();
        }
        panic!("a paste in the test window never arrived");
    }

    /// Wait, at most [`TRANSFER_PATIENCE`], until a transfer still under
    /// way can move: a pipe it reads has bytes or has ended, or one it
    /// writes has room.
    fn await_transfer_pipes(&self) {
        let clipboard = &self.shell.desk.input.clipboard;
        if !clipboard.busy() {
            return;
        }
        let pipes = clipboard
            .incoming_pipes()
            .into_iter()
            .map(|pipe| (pipe, seeddesk_wait::Interest::Readable))
            .chain(
                clipboard
                    .outgoing_pipes()
                    .into_iter()
                    .map(|pipe| (pipe, seeddesk_wait::Interest::Writable)),
            )
            .collect::<Vec<_>>();
        if !pipes.is_empty() {
            let _ =
                seeddesk_wait::first_ready(&pipes, &seeddesk_wait::Once::after(TRANSFER_PATIENCE));
        }
    }

    pub fn drag_over(&mut self, x: f64, y: f64, offered: &[&str]) -> Option<DropWish> {
        let window = self.target;
        let offered = offered
            .iter()
            .map(|format| (*format).to_owned())
            .collect::<Vec<_>>();
        self.dragging_over = Some(window);
        self.shell.desk.carry.over = Some(window);
        let shell = &mut self.shell;
        let wish = shell.app.drag_over(&mut shell.desk, window, x, y, &offered);
        self.turn();
        wish
    }

    pub fn drag_away(&mut self) -> &mut Self {
        if let Some(window) = self.dragging_over.take() {
            self.shell.desk.carry.over = None;
            let shell = &mut self.shell;
            if shell.app.drag_left(&mut shell.desk, window) {
                shell.desk.redraw(window);
            }
        }
        self.turn()
    }

    /// Drops `payloads` at `(x, y)` with `action`, pumping turns until requested read data arrives
    /// (`Application::drop_received`); panics if transfer times out.
    pub fn drop_at(
        &mut self,
        x: f64,
        y: f64,
        payloads: Vec<(String, Vec<u8>)>,
        action: DndAction,
    ) -> DropTaking {
        let window = self.target;
        let offered = payloads
            .iter()
            .map(|(format, _)| format.clone())
            .collect::<Vec<_>>();
        self.dragging_over = None;
        let shell = &mut self.shell;
        let taking = shell
            .app
            .drop_here(&mut shell.desk, window, x, y, &offered, action);
        if let DropTaking::Read(want) = taking {
            if shell.desk.input.clipboard.read_held_drop(&payloads, want) {
                shell.desk.carry.dropping_on_bench(window, action);
            } else {
                shell.desk.carry.over = None;
                shell.app.receive_drop(
                    &mut shell.desk,
                    window,
                    action,
                    Err(PasteFailure::Unsuitable),
                );
            }
        } else {
            shell.desk.carry.over = None;
        }
        shell.desk.redraw(window);
        self.turn();
        self.settle_transfers();
        taking
    }

    #[must_use]
    pub fn drop_adopted(&self) -> Option<bool> {
        self.shell.desk.carry.drop_adopted()
    }

    #[must_use]
    pub fn carried(&self) -> Option<(WindowId, &Drag)> {
        self.shell
            .desk
            .carry
            .carried()
            .map(|(window, drag)| (*window, drag))
    }

    pub fn end_carried(&mut self, action: Option<DndAction>) -> &mut Self {
        if self.shell.desk.carry.put_down().is_some() {
            self.shell.desk.press_serial = None;
            let ended = action.map_or(DragEnd::Cancelled, DragEnd::Finished);
            let shell = &mut self.shell;
            shell.app.drag_ended(&mut shell.desk, ended);
        }
        self.turn()
    }

    /// The compositor configures `window` at `size` logical pixels.
    fn configure(&mut self, window: WindowId, size: (i32, i32)) {
        let shell = &mut self.shell;
        let now = shell.desk.now();
        let Some(state) = shell.desk.state_mut(window) else {
            return;
        };
        state.retry_drawing(now);
        let size = (size.0.max(1), size.1.max(1));
        let tell = state.configured_at(size);
        state.frame_pending = false;
        if tell {
            shell.app.resized(&mut shell.desk, window, size.0, size.1);
        }
        shell.desk.redraw(window);
    }

    /// Every frame a paced window asked about has been shown: there is
    /// nothing between a test window's frame and the glass.
    fn show_pending_frames(&mut self) {
        if self.hold_frames {
            return;
        }
        let shown = self
            .shell
            .desk
            .windows
            .iter_mut()
            .filter(|state| state.frame_pending)
            .map(|state| {
                state.frame_pending = false;
                state.id
            })
            .collect::<Vec<_>>();
        let time = self.time();
        for window in shown {
            let shell = &mut self.shell;
            shell.app.frame_done(&mut shell.desk, window, time);
        }
    }

    fn next_serial(&mut self) -> u32 {
        self.serial += 1;
        self.serial
    }

    /// The moment an input event names, in milliseconds of the window's
    /// clock: wrapped, as a seat's are.
    fn time(&self) -> u32 {
        let since = self.shell.desk.now().saturating_duration_since(self.opened);
        u32::try_from(since.as_millis() % (u128::from(u32::MAX) + 1)).unwrap_or(0)
    }
}

/// Derefs to the held `A` so tests can inspect app state directly; `TestWindow` methods (`key`,
/// `press`, `click`) intentionally shadow like-named app methods so input routes through the shell.
impl<A: Application> std::ops::Deref for TestWindow<A> {
    type Target = A;

    fn deref(&self) -> &A {
        &self.shell.app
    }
}

/// Changing the app through the window sets a scene; what it changes on
/// screen shows at the next event or [`TestWindow::repaint`].
impl<A: Application> std::ops::DerefMut for TestWindow<A> {
    fn deref_mut(&mut self) -> &mut A {
        &mut self.shell.app
    }
}

const fn same(one: Modifiers, other: Modifiers) -> bool {
    one.ctrl == other.ctrl
        && one.alt == other.alt
        && one.shift == other.shift
        && one.logo == other.logo
        && one.caps_lock == other.caps_lock
        && one.num_lock == other.num_lock
}

fn middle(area: Rect) -> (f64, f64) {
    assert!(!area.is_empty(), "nothing at {area:?} to point at");
    (
        f64::from(area.x) + f64::from(area.width) / 2.0,
        f64::from(area.y) + f64::from(area.height) / 2.0,
    )
}

/// Synthesizes seat-keymap text for `keysym` + `held`, mapping Ctrl+letter to its ASCII control
/// char (windows match shortcuts by keysym, never this text).
fn typed_by(keysym: Keysym, held: Modifiers) -> Option<String> {
    let character = keysym.key_char()?;
    if held.ctrl && ('@'..='~').contains(&character.to_ascii_uppercase()) {
        let code = u32::from(character.to_ascii_uppercase()) & 0x1f;
        return char::from_u32(code).map(String::from);
    }
    let character = if held.shift {
        character.to_uppercase().next().unwrap_or(character)
    } else {
        character
    };
    Some(character.to_string())
}

#[cfg(test)]
mod tests;

/// A test observation made only after the desk's owned resources were dropped.
#[cfg(test)]
pub(super) struct AfterDrop(pub(super) Option<Box<dyn FnOnce()>>);
#[cfg(test)]
impl Drop for AfterDrop {
    fn drop(&mut self) {
        if let Some(observe) = self.0.take() {
            observe();
        }
    }
}
