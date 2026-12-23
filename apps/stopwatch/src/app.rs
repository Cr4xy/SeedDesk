//! Pure headless window state machine: events arrive with a Moment and return state changes +
//! redraw flag, letting tests drive the app without a compositor surface or real-time sleeps.
//! Clock state lives in crate::model; App holds tab, selection, input, pointer, and status-line
//! state.

use seeddesk_app_drawing::text::Text;
use seeddesk_app_drawing::widget_source;
use seeddesk_app_services::localtime::TimeZone;
use seeddesk_app_widgets::date_picker::{self, Picker, Response, Value};
use seeddesk_app_widgets::field::{Field, Outcome};
use seeddesk_app_widgets::keys::{text_field_key, Key};
use seeddesk_app_widgets::reorder::{Reorder, Swap};
use seeddesk_app_widgets::scroll_view::{Extent, ScrollView, Wheel};
use seeddesk_app_widgets::split_pane::{self, Kept, Orientation, Split, SplitPane};
use seeddesk_app_widgets::status_line::{self, Words};
use seeddesk_app_widgets::table;
use seeddesk_app_widgets::tabs::{self, Part};
use seeddesk_app_window::shell::PointerEventKind;
use seeddesk_ui::stable_list::StableList;
use seeddesk_ui::{ButtonInteraction, ButtonState, TextFieldCommand, TextFieldModifiers};

use crate::format::{self, Millis, HOUR, MINUTE};
use crate::geom::{whole_pixel, Rect};
use crate::layout::{self, Tail};
use crate::model::{self, Countdown, Missed, Moment, Session, Timer};
use crate::store::Store;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;

pub const HIT_TEST: WidgetSource = widget_source!(HitTest);

pub const CONTROL_ACTION: WidgetSource = widget_source!(Action);

pub const TAB_ACTION: WidgetSource = widget_source!(Action);

pub const CHIME_ACTION: WidgetSource = widget_source!(Action);

pub const PRESET_ACTION: WidgetSource = widget_source!(Action);

pub const TYPING_ACTION: WidgetSource = widget_source!(Action);

pub const NAMING_ACTION: WidgetSource = widget_source!(Action);

pub const PICK_ACTION: WidgetSource = widget_source!(Action);

pub const REMOVE_ACTION: WidgetSource = widget_source!(Action);

pub const SWAP_ACTION: WidgetSource = widget_source!(Action);

pub const STATUS_DEFINITION: WidgetSource = widget_source!(Definition);

pub const SCROLL_ACTION: WidgetSource = widget_source!(Action);

/// The labels this window's controls carry, in one place so that a test can
/// ask for a button by the name a person reads on it.
pub const START: &str = "Start";
pub const STOP: &str = "Stop";
pub const GO_ON: &str = "Go on";
pub const LAP: &str = "Lap";
pub const RESET: &str = "Reset";
pub const HOLD: &str = "Hold";
pub const AGAIN: &str = "Again";
pub const EXTEND: &str = "+1 min";
pub const CLEAR: &str = "Clear";
pub const ADD: &str = "Add";
pub const CHIME: &str = "Chime";
pub const STOPWATCH_TAB: &str = "Stopwatch";
pub const COUNTDOWN_TAB: &str = "Countdown";
pub const SET_LABEL: &str = "Set";
pub const NAME_LABEL: &str = "Name";
pub const REMOVE: &str = "×";
pub const NO_LAPS: &str = "No laps yet. Take one with the Lap button, or the L key.";
pub const LAP_HEADING: &str = "Lap";
pub const SPLIT_HEADING: &str = "This lap";
pub const TOTAL_HEADING: &str = "Total";

pub const EXTENSION: Millis = MINUTE;

pub const PRESETS: [(&str, Millis); 6] = [
    ("1 min", MINUTE),
    ("3 min", 3 * MINUTE),
    ("5 min", 5 * MINUTE),
    ("10 min", 10 * MINUTE),
    ("25 min", 25 * MINUTE),
    ("1 hour", HOUR),
];

pub const WHEEL_ROWS: usize = 3;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tab {
    #[default]
    Stopwatch,
    Countdown,
}

impl Tab {
    pub const ALL: [Self; 2] = [Self::Stopwatch, Self::Countdown];

    #[cfg(test)]
    #[must_use]
    pub const fn index(self) -> usize {
        match self {
            Self::Stopwatch => 0,
            Self::Countdown => 1,
        }
    }

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Stopwatch => crate::locale::text(STOPWATCH_TAB),
            Self::Countdown => crate::locale::text(COUNTDOWN_TAB),
        }
    }

    #[must_use]
    pub const fn other(self) -> Self {
        match self {
            Self::Stopwatch => Self::Countdown,
            Self::Countdown => Self::Stopwatch,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    StartStop,
    Lap,
    Reset,
    /// Start the countdown, hold it, let it go on, or run it again.
    Countdown,
    Extend,
    Clear,
    Add,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Control {
    pub action: Action,
    pub label: &'static str,
    pub enabled: bool,
    /// The one the Enter key would press, drawn in the window's own colour.
    pub primary: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Tab(Tab),
    Chime,
    Control(usize),
    Preset(usize),
    /// The line a countdown's length is typed into.
    Field,
    /// The button at the end of that line, which opens the clock beside it.
    PickLength,
    NameField,
    Tile(usize),
    Remove(usize),
    /// The lap list's scrollbar, where a press anywhere takes hold of its
    /// thumb.
    Thumb,
    PresetThumb,
    GridThumb,
    Retry,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Focus {
    Length,
    Name,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TickDamage {
    #[default]
    None,
    /// Only the dials, digits, and the lines under them moved with the clock.
    Face,
    /// A countdown changed colour or finished, or an alarm reported a problem,
    /// changing controls or status outside the faces too.
    Full,
}

#[derive(Clone, Debug)]
struct HeldPress {
    target: Option<Target>,
    timer: Option<u64>,
    control: Option<Control>,
    tab: Tab,
    countdown: Countdown,
    total: Result<Millis, &'static str>,
    /// The clock owner the press was made against.
    epoch: Option<u64>,
}

#[derive(Clone, Debug)]
struct FrozenControls {
    buttons: Vec<Control>,
    countdown: Countdown,
}

#[path = "view.rs"]
mod view;

pub struct App {
    pub view: Option<view::View>,
    pub input_now: std::time::Instant,
    pub lap_cache: std::cell::RefCell<model::LapCache>,
    pub text: Text,
    #[cfg(test)]
    pub store: Store,
    pub zone: TimeZone,
    pub session: Session,
    pub width: i32,
    pub height: i32,
    pub tab: Tab,
    /// Index of the selected countdown that controls and length/name fields act on.
    pub picked: usize,
    /// The line that countdown's length is typed into.
    pub field: Field,
    /// The clock its length is picked in beside that line, open or not.
    pub picker: Picker,
    /// True until a picker part changes; preserves sub-second/raw text when confirming unchanged
    /// (picker holds whole seconds).
    picker_unchanged: bool,
    pub name_field: Field,
    pub focus: Option<Focus>,
    /// How far down the lap list is, counted in laps scrolled past, and its
    /// thumb while the pointer holds it.
    pub scroll: ScrollView,
    pub preset_scroll: ScrollView,
    pub grid_scroll: ScrollView,
    pub pointer: Option<(f64, f64)>,
    pub buttons: ButtonInteraction<Target>,
    pub retry_moved: seeddesk_ui::moved_controls::MovedControls<Target, Rect, bool>,
    stable: StableList<u64, HeldPress>,
    timer_ids: Vec<u64>,
    frozen_controls: Option<FrozenControls>,
    #[cfg(test)]
    pub(crate) test_owner: Option<std::rc::Rc<std::cell::RefCell<crate::fixture::Owner>>>,
    /// What was said along the bottom, or nothing while the window is only
    /// describing itself.
    pub said: status_line::Status,
    pub now: Moment,
    pub laps_split: SplitPane,
    /// A countdown's face being dragged onto another's, where letting go
    /// swaps the two countdowns' places.
    pub face_drag: Reorder,
    /// Tab-separated laps queued for the shell to place on the desktop clipboard.
    pending_copy: Option<String>,
    /// True once the initial tab has been chosen (explicitly, by startup state,
    /// or by the first connected clock snapshot) so later snapshots never jump tabs.
    tab_chosen: bool,
    /// True once an explicit `app_activation` section request chose a tab, so a
    /// late startup-state restore does not override it.
    activated_tab: bool,
}

impl App {
    #[must_use]
    pub fn new(
        text: Text,
        store: Store,
        mut session: Session,
        zone: TimeZone,
        now: Moment,
    ) -> Self {
        #[cfg(not(test))]
        let _ = store;
        session.normalize();
        let count = u64::try_from(session.countdowns.len()).expect("timer identities");
        let mut app = Self {
            view: None,
            input_now: std::time::Instant::now(),
            lap_cache: std::cell::RefCell::new(model::LapCache::default()),
            text,
            #[cfg(test)]
            store,
            zone,
            session,
            width: theme::INITIAL_WIDTH,
            height: theme::INITIAL_HEIGHT,
            tab: Tab::Stopwatch,
            picked: 0,
            field: Field::new(String::new()),
            picker: Picker::new(format::LENGTH),
            picker_unchanged: false,
            name_field: Field::new(String::new()).with_limit(usize::MAX),
            focus: None,
            scroll: ScrollView::new(),
            preset_scroll: ScrollView::new(),
            grid_scroll: ScrollView::new(),
            pointer: None,
            buttons: ButtonInteraction::new(),
            retry_moved: seeddesk_ui::moved_controls::MovedControls::default(),
            stable: StableList::default(),
            timer_ids: (0..count).collect(),
            frozen_controls: None,
            #[cfg(test)]
            test_owner: None,
            said: status_line::Status::new(),
            now,
            laps_split: SplitPane::new(
                "laps",
                Orientation::Stacked,
                Kept::Second,
                theme::laps_sizes,
            ),
            face_drag: Reorder::default(),
            pending_copy: None,
            tab_chosen: false,
            activated_tab: false,
        };
        app.lap_cache
            .borrow_mut()
            .update(&app.session.stopwatch.laps, 1);
        app.load_fields();
        app
    }

    #[cfg(test)]
    pub fn say(&mut self, text: impl Into<String>) {
        self.said.say(Words::quiet(text));
    }

    pub fn complain(&mut self, text: impl Into<String>) {
        self.said.say(Words::trouble(text));
    }
    pub(super) fn complain_owned(
        &mut self,
        message: seeddesk_app_services::regional::OwnedMessage,
    ) {
        crate::locale::say(
            &mut self.said,
            message,
            seeddesk_app_widgets::status_line::Tone::Trouble,
            String::new(),
        );
    }

    pub fn resized(&mut self, width: i32, height: i32) {
        self.width = width.max(1);
        self.height = height.max(1);
        self.clamp_scroll();
        self.sync_retry_moved();
    }

    pub fn retry_pointer_enabled(&self) -> bool {
        self.retry_available() && self.retry_moved.enabled(&Target::Retry, self.input_now)
    }

    pub(crate) fn sync_retry_moved(&mut self) {
        let visible = self.retry_visible();
        let retry = if visible {
            layout::compute(self).retry
        } else {
            Rect::EMPTY
        };
        self.retry_moved.observe(
            visible,
            (visible && !retry.is_empty()).then_some((Target::Retry, retry)),
            self.input_now,
        );
    }

    pub fn moved_wait(&self, now: std::time::Instant) -> Option<std::time::Duration> {
        self.retry_moved.wait(now)
    }

    pub fn expire_moved(&mut self, now: std::time::Instant) -> bool {
        self.retry_moved.expire(now)
    }

    /// One countdown on the list, by where it stands. A place past the end
    /// answers the last, so that a face is never of nothing.
    #[must_use]
    pub fn timer_of(&self, index: usize) -> &Timer {
        let index = index.min(self.session.countdowns.len().saturating_sub(1));
        &self.session.countdowns[index]
    }

    #[must_use]
    pub fn countdown_of(&self, index: usize) -> Countdown {
        self.timer_of(index).countdown
    }

    #[must_use]
    pub fn picked_timer(&self) -> &Timer {
        self.timer_of(self.picked)
    }

    #[must_use]
    pub fn countdown(&self) -> Countdown {
        self.picked_timer().countdown
    }

    fn load_fields(&mut self) {
        self.picked = self
            .picked
            .min(self.session.countdowns.len().saturating_sub(1));
        let timer = self.picked_timer();
        let length = timer.length();
        let name = timer.name.clone();
        self.field.set(format::editable_duration(length));
        self.name_field.set(name);
        if let Some(view) = &mut self.view {
            view.remember_duration_baseline(self.field.text());
            view.remember_name_baseline(self.name_field.text());
        }
    }

    pub fn pick(&mut self, index: usize) -> bool {
        if index >= self.session.countdowns.len() {
            return false;
        }
        self.discard_automatic_selection();
        // Re-picking the active countdown discards an unapplied draft if fields differ from it.
        if index == self.picked && self.focus.is_none() && self.fields_follow_picked() {
            return self.reveal_picked();
        }
        self.blur();
        self.keep_fields();
        self.picked = index;
        self.frozen_controls = None;
        if !self.take_fields() {
            self.load_fields();
        }
        self.reveal_picked();
        true
    }

    fn pick_by(&mut self, steps: isize) -> bool {
        let last = self.session.countdowns.len().saturating_sub(1);
        let wanted = isize::try_from(self.picked)
            .unwrap_or(isize::MAX)
            .saturating_add(steps)
            .clamp(0, isize::try_from(last).unwrap_or(isize::MAX));
        self.pick(usize::try_from(wanted).unwrap_or(0))
    }

    /// Adds a countdown, selects it, and focuses its length field so typing immediately sets its
    /// duration.
    pub fn add_countdown(&mut self) -> bool {
        self.discard_automatic_selection();
        self.send_operation(crate::clock::Operation::Add)
    }

    pub fn remove_countdown(&mut self, index: usize) -> bool {
        self.timer_id(index)
            .is_some_and(|timer| self.send_operation(crate::clock::Operation::Remove(timer)))
    }

    /// Swaps two countdowns in place; each keeps its clock, name, and selection state (picked
    /// follows the timer).
    pub fn swap_countdowns(&mut self, swap: Swap) -> bool {
        self.timer_id(swap.from)
            .zip(self.timer_id(swap.onto))
            .is_some_and(|(one, other)| {
                self.send_operation(crate::clock::Operation::Swap(one, other))
            })
    }

    fn face_cells(&self) -> (Rect, Vec<(usize, Rect)>) {
        let layout = layout::compute(self);
        let cells = layout
            .faces
            .iter()
            .map(|face| (face.index, face.cell.intersect(layout.face_view)))
            .collect();
        (layout.face_view, cells)
    }

    #[must_use]
    pub fn face_text_of(&self, index: usize) -> String {
        if self.tab == Tab::Stopwatch {
            let watch = &self.session.stopwatch;
            let elapsed = watch.elapsed_at(self.now);
            if !watch.is_running() && !watch.is_clear() {
                return crate::paint::with_hundredths(elapsed);
            }
            return format::clock(elapsed);
        }
        let clock = format::clock(self.face_millis_of(index));
        // A countdown that has run out counts how long ago that was, and the
        // sign is what says the figure changed direction.
        if self.countdown_of(index).is_ringing() {
            format!("+{clock}")
        } else {
            clock
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn face_text(&self) -> String {
        self.face_text_of(self.picked)
    }

    #[must_use]
    pub fn face_millis_of(&self, index: usize) -> Millis {
        match self.tab {
            Tab::Stopwatch => self.session.stopwatch.elapsed_at(self.now),
            Tab::Countdown => {
                let timer = self.timer_of(index);
                match timer.countdown {
                    // Idle selected face previews what Start would run (`typed_or_remembered`),
                    // rather than a static field.
                    Countdown::Idle if index == self.picked => self.typed_or_remembered(),
                    Countdown::Idle => timer.set,
                    Countdown::Ringing(_) => timer.countdown.overtime_at(self.now),
                    _ => timer.countdown.remaining_at(self.now),
                }
            }
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn face_millis(&self) -> Millis {
        self.face_millis_of(self.picked)
    }

    #[must_use]
    pub fn typed_or_remembered(&self) -> Millis {
        format::parse_duration(self.field.text()).unwrap_or_else(|| self.picked_timer().set)
    }

    #[must_use]
    pub fn title_of(&self, index: usize) -> String {
        match self.tab {
            Tab::Stopwatch => String::new(),
            Tab::Countdown => self.timer_of(index).label().to_owned(),
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn title(&self) -> String {
        self.title_of(self.picked)
    }

    #[must_use]
    pub fn note_of(&self, index: usize) -> String {
        match self.tab {
            Tab::Stopwatch => {
                let watch = &self.session.stopwatch;
                let lap = watch.laps.len();
                if watch.is_running() && lap > 0 {
                    crate::locale::message(
                        "On lap {number} · {elapsed}",
                        &[
                            ("number", &(lap + 1).to_string()),
                            (
                                "elapsed",
                                &(format::clock(watch.running_split(self.now))).to_string(),
                            ),
                        ],
                    )
                } else if watch.is_running() {
                    crate::locale::text("Running").to_owned()
                } else if watch.is_clear() {
                    crate::locale::text("Ready").to_owned()
                } else {
                    crate::locale::text("Stopped").to_owned()
                }
            }
            Tab::Countdown => match self.countdown_of(index) {
                Countdown::Idle => crate::locale::text("Ready to count down").to_owned(),
                Countdown::Running(deadline) => crate::locale::message(
                    "of {duration}",
                    &[("duration", &(format::phrase(deadline.total)).to_string())],
                ),
                Countdown::Held(rest) => crate::locale::message(
                    "Held · of {duration}",
                    &[("duration", &(format::phrase(rest.total)).to_string())],
                ),
                Countdown::Ringing(ran_out) => crate::locale::message(
                    "Finished at {time}",
                    &[(
                        "time",
                        &(format::time_of_day(ran_out.at, &self.zone)).to_string(),
                    )],
                ),
            },
        }
    }

    #[cfg(test)]
    #[must_use]
    pub fn note(&self) -> String {
        self.note_of(self.picked)
    }

    /// Second line under a face: when the countdown started and when it will end, or empty when
    /// inapplicable.
    #[must_use]
    pub fn detail_of(&self, index: usize) -> String {
        self.detail_worded(index, true)
    }

    #[cfg(test)]
    #[must_use]
    pub fn detail(&self) -> String {
        self.detail_of(self.picked)
    }

    /// Fits the detail line into `width` near the narrow bottom of the dial ring: full -> compact
    /// -> end time only -> empty.
    /// Never truncates mid-word with an ellipsis, as end time alone is most useful at a glance.
    #[must_use]
    pub fn detail_within_of(&self, index: usize, width: i32) -> String {
        let fits = |line: &str| self.text.measure(line, theme::small_text_size()) <= width;
        let whole = self.detail_of(index);
        if fits(&whole) {
            return whole;
        }
        let shorter = self.detail_worded(index, false);
        if fits(&shorter) {
            return shorter;
        }
        if let Some(ends) = self.countdown_of(index).ends_at() {
            let end = crate::locale::message(
                "ends {time}",
                &[("time", &(format::time_of_day(ends, &self.zone)).to_string())],
            );
            if fits(&end) {
                return end;
            }
        }
        String::new()
    }

    #[cfg(test)]
    #[must_use]
    pub fn detail_within(&self, width: i32) -> String {
        self.detail_within_of(self.picked, width)
    }

    fn detail_worded(&self, index: usize, with_at: bool) -> String {
        if self.tab != Tab::Countdown {
            return String::new();
        }
        let countdown = self.countdown_of(index);
        let Some(started) = countdown.started_at() else {
            return String::new();
        };
        let started = format::time_of_day(started, &self.zone);
        match countdown.ends_at() {
            Some(ends) => crate::locale::message(
                if with_at {
                    "Started at {started} · ends at {ends}"
                } else {
                    "Started {started} · ends {ends}"
                },
                &[
                    ("started", &started),
                    ("ends", &format::time_of_day(ends, &self.zone)),
                ],
            ),
            None => crate::locale::message(
                if with_at {
                    "Started at {started}"
                } else {
                    "Started {started}"
                },
                &[("started", &started)],
            ),
        }
    }

    /// Button slots never change count or position within a tab across clock state transitions,
    /// preventing misclicks from shifting buttons.
    #[must_use]
    pub fn controls(&self) -> Vec<Control> {
        let mut controls = self.controls_raw();
        if !self.clock_controls_ready() {
            for control in &mut controls {
                control.enabled = false;
            }
        }
        controls
    }

    fn controls_raw(&self) -> Vec<Control> {
        if let Some(controls) = &self.frozen_controls {
            return controls.buttons.clone();
        }
        self.controls_live()
    }

    /// The row of buttons derived directly from the current clock state,
    /// without hover-freeze or connection-availability overrides.
    fn controls_live(&self) -> Vec<Control> {
        match self.tab {
            Tab::Stopwatch => {
                let watch = &self.session.stopwatch;
                vec![
                    Control {
                        action: Action::StartStop,
                        label: if watch.is_running() {
                            STOP
                        } else if watch.is_clear() {
                            START
                        } else {
                            GO_ON
                        },
                        enabled: true,
                        primary: true,
                    },
                    Control {
                        action: Action::Lap,
                        label: LAP,
                        enabled: watch.is_running(),
                        primary: false,
                    },
                    Control {
                        action: Action::Reset,
                        label: RESET,
                        enabled: !watch.is_running() && !watch.is_clear(),
                        primary: false,
                    },
                ]
            }
            Tab::Countdown => {
                let countdown = self.countdown();
                vec![
                    Control {
                        action: Action::Countdown,
                        label: match countdown {
                            Countdown::Idle => START,
                            Countdown::Running(_) => HOLD,
                            Countdown::Held(_) => GO_ON,
                            Countdown::Ringing(_) => AGAIN,
                        },
                        enabled: countdown.is_set() || self.typed_or_remembered() > 0,
                        primary: true,
                    },
                    Control {
                        action: Action::Extend,
                        label: EXTEND,
                        enabled: countdown.is_set(),
                        primary: false,
                    },
                    Control {
                        action: Action::Clear,
                        label: CLEAR,
                        enabled: countdown.is_set(),
                        primary: false,
                    },
                    Control {
                        action: Action::Add,
                        label: ADD,
                        enabled: self.can_add(),
                        primary: false,
                    },
                ]
            }
        }
    }

    #[must_use]
    pub fn chime_label(&self) -> &'static str {
        crate::desktop::chime_label()
    }

    #[must_use]
    pub fn can_add(&self) -> bool {
        true
    }

    pub fn tick(&mut self, now: Moment) -> TickDamage {
        let accent = layout::accent(self);
        let was_counting = self.session.is_counting();
        self.now = now;
        if layout::accent(self) != accent {
            TickDamage::Full
        } else if was_counting {
            TickDamage::Face
        } else {
            TickDamage::None
        }
    }

    /// Whether anything on a face is changing by itself, which is what
    /// decides whether this window needs waking again in a moment.
    #[must_use]
    pub fn is_counting(&self) -> bool {
        self.session.is_counting()
    }

    pub fn act(&mut self, action: Action) -> bool {
        if matches!(action, Action::Lap) && !self.session.stopwatch.is_running() {
            return false;
        }
        if matches!(
            action,
            Action::Countdown | Action::Clear | Action::StartStop
        ) {
            self.discard_automatic_selection();
        }
        use crate::clock::Operation;
        let timer = self.current_timer_id();
        let operation = match action {
            Action::StartStop => return self.start_stop(!self.session.stopwatch.is_running()),
            Action::Lap => Operation::Lap,
            Action::Reset => Operation::Reset,
            Action::Add => return self.add_countdown(),
            Action::Extend => match timer {
                Some(timer) => Operation::Extend {
                    timer,
                    extra: EXTENSION,
                },
                None => return false,
            },
            Action::Clear => match timer {
                Some(timer) => Operation::Clear(timer),
                None => return false,
            },
            Action::Countdown => {
                let Some(timer) = timer else {
                    return false;
                };
                match self.countdown() {
                    Countdown::Idle => match self.start_total() {
                        Ok(total) => Operation::StartCountdown { timer, total },
                        Err(reason) => {
                            self.complain_owned(crate::locale::owned(reason, &[], None));
                            return true;
                        }
                    },
                    Countdown::Running(_) => Operation::Hold(timer),
                    Countdown::Held(_) => Operation::Resume(timer),
                    Countdown::Ringing(_) => Operation::Restart(timer),
                }
            }
        };
        self.send_operation(operation)
    }

    fn start_stop(&mut self, start: bool) -> bool {
        self.discard_automatic_selection();
        self.send_operation(if start {
            crate::clock::Operation::Start
        } else {
            crate::clock::Operation::Stop
        })
    }

    fn start_total(&self) -> Result<Millis, &'static str> {
        let typed = self.field.text().trim();
        let total = if typed.is_empty() {
            self.picked_timer().set
        } else {
            format::parse_duration(typed)
                .ok_or_else(|| format::refusal_key(typed).unwrap_or(format::DURATION_REFUSED))?
        };
        if total == 0 {
            Err(format::DURATION_REFUSED)
        } else {
            Ok(total)
        }
    }

    /// Start from the duration resolved at the input event.
    fn start_resolved(&mut self, total: Result<Millis, &'static str>) -> bool {
        self.discard_automatic_selection();
        match total {
            Ok(total) => self.current_timer_id().is_some_and(|timer| {
                self.send_operation(crate::clock::Operation::StartCountdown { timer, total })
            }),
            Err(reason) => {
                self.complain_owned(crate::locale::owned(reason, &[], None));
                true
            }
        }
    }

    fn start_countdown(&mut self) -> bool {
        self.start_resolved(self.start_total())
    }

    /// Confirms Enter in the countdown length field: starts Idle, sets a new
    /// duration when edited on Running/Held (or blurs untouched so Enter never
    /// restarts a live countdown by accident), and restarts Ringing with the
    /// typed duration.
    pub(crate) fn confirm_length_field(&mut self) -> bool {
        match self.countdown() {
            Countdown::Idle => {
                self.focus = None;
                self.start_countdown()
            }
            Countdown::Ringing(_) => match self.start_total() {
                Ok(total) => {
                    self.focus = None;
                    self.run_countdown(total)
                }
                Err(reason) => {
                    self.complain_owned(crate::locale::owned(reason, &[], None));
                    true
                }
            },
            Countdown::Running(_) | Countdown::Held(_) => {
                let unchanged = self.view.as_ref().map_or_else(
                    || self.field.text() == format::editable_duration(self.picked_timer().length()),
                    |view| self.field.text() == view.duration_base,
                );
                if unchanged {
                    self.focus = None;
                    return true;
                }
                match self.start_total() {
                    Ok(total) => {
                        self.focus = None;
                        self.run_countdown(total)
                    }
                    Err(reason) => {
                        self.complain_owned(crate::locale::owned(reason, &[], None));
                        true
                    }
                }
            }
        }
    }

    pub fn run_countdown(&mut self, total: Millis) -> bool {
        self.discard_automatic_selection();
        self.current_timer_id().is_some_and(|timer| {
            self.send_operation(crate::clock::Operation::SetCountdown { timer, total })
        })
    }

    pub fn toggle_chime(&mut self) -> bool {
        self.send_operation(crate::clock::Operation::SetChime(self.session.muted))
    }

    pub fn show(&mut self, tab: Tab) -> bool {
        self.tab_chosen = true;
        self.discard_automatic_selection();
        if self.tab == tab {
            return false;
        }
        self.stable.discard_pending();
        self.blur();
        self.picker.close();
        self.tab = tab;
        self.frozen_controls = None;
        self.said.clear();
        self.clamp_scroll();
        self.reveal_picked();
        true
    }

    pub fn activate_tab(&mut self, tab: Tab) -> bool {
        self.activated_tab = true;
        self.show(tab)
    }

    pub(crate) fn restore_startup_tab(&mut self, tab: Tab) -> bool {
        if self.activated_tab {
            return false;
        }
        self.show(tab)
    }

    /// Formats recorded laps chronologically (`1..=N`) as tab-separated values
    /// with a fixed `.` decimal mark so spreadsheets parse them cleanly in every locale.
    #[must_use]
    pub fn laps_tsv(&self) -> String {
        let mut out = format!(
            "{}\t{}\t{}\n",
            crate::locale::text(LAP_HEADING),
            crate::locale::text(SPLIT_HEADING),
            crate::locale::text(TOTAL_HEADING),
        );
        let mut previous = 0;
        for (index, &total) in self.session.stopwatch.laps.iter().enumerate() {
            let split = total.saturating_sub(previous);
            previous = total;
            let lap = index + 1;
            out.push_str(&format!(
                "{lap}\t{}.{}\t{}.{}\n",
                format::clock(split),
                format::hundredths(split),
                format::clock(total),
                format::hundredths(total),
            ));
        }
        out
    }

    pub fn copy_laps(&mut self) -> bool {
        if self.tab != Tab::Stopwatch || self.session.stopwatch.laps.is_empty() {
            return false;
        }
        self.pending_copy = Some(self.laps_tsv());
        let count = u64::try_from(self.session.stopwatch.laps.len()).unwrap_or(u64::MAX);
        crate::locale::say(
            &mut self.said,
            crate::locale::owned("copied.laps", &[], Some(count)),
            status_line::Tone::Quiet,
            String::new(),
        );
        true
    }

    pub fn take_copy(&mut self) -> Option<String> {
        self.pending_copy.take()
    }

    /// Swallows the silencing press/key so swatting an alarm does not also trigger the underlying
    /// button.
    pub(crate) fn hushed(&mut self) -> bool {
        if !self.clock_ringing() {
            return false;
        }
        self.send_operation(crate::clock::Operation::Silence)
    }

    /// Trims name whitespace only on blur so trailing spaces aren't eaten mid-typing.
    fn blur(&mut self) {
        #[cfg(test)]
        crate::fixture::connect(self);
        if self.focus.take() == Some(Focus::Name) {
            let trimmed = model::trimmed_name(self.name_field.text());
            if trimmed != self.name_field.text() {
                self.name_field.set(trimmed);
                self.queue_name();
            }
            self.flush_names();
        }
    }

    #[must_use]
    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        let layout = layout::compute(self);
        if !layout.retry.is_empty() && layout.retry.holds(x, y) && self.retry_pointer_enabled() {
            return Some(Target::Retry);
        }
        if let Some(Part::Tab(index)) = layout.tabs.strip.part_at(x, y) {
            return Tab::ALL.get(index).map(|tab| Target::Tab(*tab));
        }
        if layout.tabs.chime.holds(x, y) {
            return Some(Target::Chime);
        }
        if layout.grid_bar.is_shown() && layout.grid_bar.track.holds(x, y) {
            return Some(Target::GridThumb);
        }
        for (index, control) in layout.controls.iter().enumerate() {
            if control.area.holds(x, y) && control.control.enabled {
                return Some(Target::Control(index));
            }
        }
        if let Some(face) = layout.face_at(x, y) {
            if face.remove.holds(x, y) {
                return Some(Target::Remove(face.index));
            }
            // Stopwatch face is non-interactive; countdown faces are clickable to select them.
            if self.tab == Tab::Countdown {
                return Some(Target::Tile(face.index));
            }
        }
        match &layout.tail {
            Tail::Laps(laps) => {
                if let Some(table::Part::Thumb | table::Part::Track) =
                    laps.table.part_at(&layout::lap_columns(), x, y)
                {
                    return Some(Target::Thumb);
                }
            }
            Tail::Setter(setter) => {
                if let Some(target) = setter.tree.hit(x, y) {
                    return Some(target);
                }
            }
        }
        None
    }

    /// Builds the two tab descriptors for rendering or layout measurement (`hovered` is `None` when
    /// measuring).
    #[must_use]
    pub fn tab_strip(&self, hovered: Option<Target>) -> [tabs::Tab<'static>; 2] {
        Tab::ALL.map(|tab| {
            let target = Target::Tab(tab);
            tabs::Tab::new(tab.label())
                .chosen(self.tab == tab)
                .state(self.buttons.state(&target, hovered.as_ref(), true))
        })
    }

    #[must_use]
    pub fn hovered(&self) -> Option<Target> {
        let (x, y) = self.pointer?;
        self.target_at(x, y)
    }

    /// The ordinary button under the pointer, for the shared frontend cursor.
    pub fn hovered_button_state(&self) -> Option<ButtonState> {
        let target = self.hovered()?;
        let enabled = match target {
            Target::Chime | Target::Preset(_) | Target::Remove(_) => self.clock_controls_ready(),
            Target::Tile(_) | Target::PickLength => true,
            Target::Retry => self.retry_pointer_enabled(),
            Target::Control(index) => self.controls().get(index).is_some_and(|item| item.enabled),
            Target::Tab(_)
            | Target::Field
            | Target::NameField
            | Target::Thumb
            | Target::PresetThumb
            | Target::GridThumb => return None,
        };
        Some(self.buttons.state(&target, Some(&target), enabled))
    }

    pub fn pointer_moved(&mut self, x: f64, y: f64) -> bool {
        #[cfg(test)]
        crate::fixture::connect(self);
        let before = self.hovered();
        self.pointer = Some((x, y));
        self.settle_clock_reply();
        let settled = self.settle_list();
        if let Some(layout) = self.picker_layout() {
            return settled | self.picker.hover(&layout, Some((x, y)));
        }
        if self.scroll.held() || self.preset_scroll.held() || self.grid_scroll.held() {
            self.drag_to(x, y);
            return true;
        }
        let mut dragged = false;
        if self.face_drag.held() {
            let was_dragging = self.face_drag.dragging();
            let (view, cells) = self.face_cells();
            dragged = self.face_drag.motion_onto_indexed(
                view,
                &cells,
                self.session.countdowns.len(),
                x,
                y,
            );
            if self.face_drag.dragging() && !was_dragging {
                // A press that became a drag is no longer a press on the face
                // it started on, and picks nothing when it ends.
                self.buttons.cancel();
            }
        }
        settled | dragged | (before != self.hovered())
    }

    pub fn pointer_left(&mut self) -> bool {
        if self.pointer.is_none() {
            return false;
        }
        if let Some(layout) = self.picker_layout() {
            self.picker.hover(&layout, None);
        }
        self.pointer = None;
        self.buttons.cancel();
        self.face_drag.cancel();
        self.grid_scroll.release();
        self.preset_scroll.release();
        self.scroll.release();
        self.stable.release();
        self.settle_list();
        self.settle_clock_reply();
        true
    }

    pub fn press(&mut self) -> bool {
        #[cfg(test)]
        crate::fixture::connect(self);
        self.tab_chosen = true;
        if self.pointer.is_some_and(|(x, y)| {
            self.retry_moved
                .blocked_at(self.input_now, |rect| rect.holds(x, y))
        }) {
            return false;
        }
        let target = self.hovered();
        let timer = match target {
            Some(Target::Tile(index) | Target::Remove(index)) => self.timer_ids.get(index).copied(),
            _ => self.timer_ids.get(self.picked).copied(),
        };
        let control = match target {
            Some(Target::Control(index)) => self.controls().get(index).copied(),
            _ => None,
        };
        self.stable.press(HeldPress {
            target,
            timer,
            control,
            tab: self.tab,
            countdown: self
                .frozen_controls
                .as_ref()
                .map_or(self.countdown(), |controls| controls.countdown),
            total: self.start_total(),
            epoch: self.clock_epoch(),
        });
        // Chime toggle acts directly instead of merely hushing a ringing alarm.
        if target != Some(Target::Chime) && self.hushed() {
            return true;
        }
        // An open clock takes every press: one off it puts it away.
        if let (Some(layout), Some((x, y))) = (self.picker_layout(), self.pointer) {
            let response = self.picker.press(&layout, x, y);
            return self.picked(response);
        }
        if let (Some(Target::Thumb), Some((x, y))) = (target, self.pointer) {
            // Clicking the scrollbar track jumps the list so the thumb lands under the pointer for
            // immediate dragging.
            let layout = layout::compute(self);
            if let Some(laps) = layout.laps() {
                self.scroll.press(laps.table.bar, x, y, laps.table.extent());
            }
            return true;
        }
        if let (Some(Target::PresetThumb), Some((x, y))) = (target, self.pointer) {
            if let Some(setter) = layout::compute(self).setter() {
                self.preset_scroll
                    .press(setter.preset_bar(), x, y, setter.preset_extent());
            }
            return true;
        }
        if let (Some(Target::GridThumb), Some((x, y))) = (target, self.pointer) {
            let layout = layout::compute(self);
            self.grid_scroll
                .press(layout.grid_bar, x, y, layout.grid_extent);
            return true;
        }
        // A press anywhere that is not the line being typed into gives the
        // keys back to the window, which is what makes Space mean Start again.
        let was_focused = self.focus;
        match target {
            Some(Target::Field) if self.focus == Some(Focus::Length) => {}
            Some(Target::NameField) if self.focus == Some(Focus::Name) => {}
            _ => self.blur(),
        }
        // With multiple faces, a tile press starts tracking a potential drag while still acting as
        // click-to-pick if released before the drag threshold.
        let count = self.session.countdowns.len();
        if let (Some(Target::Tile(index)), Some((x, y))) = (target, self.pointer) {
            if count > 1 {
                self.face_drag.press(index, count, x, y);
            }
        }
        let armed = self.buttons.press(target);
        armed || was_focused != self.focus
    }

    pub fn release(&mut self) -> bool {
        let captured = self.stable.release();
        let changed = self.release_captured(captured);
        if changed {
            self.frozen_controls = None;
        }
        let settled = self.settle_list();
        self.settle_clock_reply();
        settled | changed
    }

    fn release_captured(&mut self, captured: Option<HeldPress>) -> bool {
        if self.scroll.release() | self.preset_scroll.release() | self.grid_scroll.release() {
            return true;
        }
        if self.picker.release() {
            return true;
        }
        let dragged = self.face_drag.dragging();
        if let Some(swap) = self.face_drag.release_swap(self.session.countdowns.len()) {
            // Only swaps if the timer ID captured at press time still occupies `swap.from`.
            let held = captured.and_then(|press| press.timer);
            if held.is_some() && held == self.timer_ids.get(swap.from).copied() {
                self.swap_countdowns(swap);
            }
            return true;
        }
        if dragged {
            // Drag ended without a swap (dropped outside or onto origin): still redraw to clear
            // drop-target highlight.
            return true;
        }
        let hovered = self.hovered();
        // A press that ends somewhere else activates nothing, but the button
        // it was holding down has to stop looking held down.
        let was_armed = self.buttons.armed().is_some();
        let Some(target) = self.buttons.release(hovered.as_ref()) else {
            return was_armed;
        };
        let Some(captured) = captured else {
            return was_armed;
        };
        if captured.target != Some(target) {
            return was_armed;
        }
        let index = captured
            .timer
            .and_then(|id| self.timer_ids.iter().position(|held| *held == id));
        if matches!(
            target,
            Target::Chime | Target::Preset(_) | Target::Remove(_)
        ) && !self.clock_controls_ready()
        {
            return false;
        }
        match target {
            Target::Retry => self.retry_pointer_enabled() && self.retry_clock(),
            Target::Tab(tab) => self.show(tab),
            Target::Chime => self.toggle_chime(),
            Target::Control(_) => {
                let Some(control) = captured.control else {
                    return false;
                };
                if !control.enabled {
                    return false;
                }
                if control.action == Action::StartStop {
                    // Ignore release if another view changed stopwatch/epoch state since press,
                    // preventing accidental toggle.
                    let start = control.label != STOP;
                    if captured.epoch != self.clock_epoch() || self.stopwatch_running_now() == start
                    {
                        return true;
                    }
                    return self.start_stop(start);
                }
                if captured.tab == Tab::Countdown && control.action != Action::Add {
                    let Some(index) = index else {
                        return false;
                    };
                    self.pick(index);
                    if control.action == Action::Countdown {
                        // Hold can never become Again when that timer expires.
                        if std::mem::discriminant(&self.countdown())
                            != std::mem::discriminant(&captured.countdown)
                        {
                            return true;
                        }
                        if captured.countdown == Countdown::Idle {
                            return self.start_resolved(captured.total);
                        }
                    }
                }
                self.act(control.action)
            }
            Target::Preset(index) => {
                let Some((_, total)) = PRESETS.get(index).copied() else {
                    return false;
                };
                self.run_countdown(total)
            }
            Target::Field => {
                self.focus = Some(Focus::Length);
                self.place_caret(Focus::Length);
                true
            }
            Target::PickLength => self.open_picker(),
            Target::NameField => {
                self.focus = Some(Focus::Name);
                self.place_caret(Focus::Name);
                true
            }
            Target::Tile(_) => index.is_some_and(|index| self.pick(index)),
            Target::Remove(_) => index.is_some_and(|index| self.remove_countdown(index)),
            Target::Thumb | Target::PresetThumb | Target::GridThumb => true,
        }
    }

    fn may_pick_automatically(&self) -> bool {
        self.focus.is_none()
            && !self.picker.is_open()
            && self.field.text() == format::editable_duration(self.picked_timer().length())
    }

    fn pick_automatically(&mut self, id: u64) -> bool {
        if !self.may_pick_automatically() {
            self.stable.discard_pending();
            return false;
        }
        self.timer_ids
            .iter()
            .position(|held| *held == id)
            .is_some_and(|index| self.pick(index))
    }

    fn settle_list(&mut self) -> bool {
        let over = self.pointer.is_some_and(|(x, y)| {
            x >= 0.0 && y >= 0.0 && x < f64::from(self.width) && y < f64::from(self.height)
        });
        if !self.may_pick_automatically() {
            self.stable.discard_pending();
        }
        let pending = self.stable.pointer(over);
        let changed = !self.stable.protected() && self.frozen_controls.take().is_some();
        pending.is_some_and(|id| self.pick_automatically(id)) | changed
    }

    fn place_caret(&mut self, which: Focus) {
        let Some((x, _)) = self.pointer else {
            match which {
                Focus::Length => self.field.select_all(),
                Focus::Name => self.name_field.select_all(),
            }
            return;
        };
        let layout = layout::compute(self);
        let Some(setter) = layout.setter() else {
            return;
        };
        let inside = setter.words(which);
        let field = match which {
            Focus::Length => &mut self.field,
            Focus::Name => &mut self.name_field,
        };
        let index = seeddesk_app_widgets::controls::field_index_at(
            &self.text,
            field,
            inside,
            whole_pixel(x),
        );
        field.place_caret(index, false);
    }

    fn drag_to(&mut self, x: f64, y: f64) {
        let layout = layout::compute(self);
        self.grid_scroll
            .drag(layout.grid_bar, x, y, layout.grid_extent);
        if let Some(laps) = layout.laps() {
            self.scroll.drag(laps.table.bar, x, y, laps.table.extent());
        }
        if let Some(setter) = layout.setter() {
            self.preset_scroll
                .drag(setter.preset_bar(), x, y, setter.preset_extent());
        }
    }

    fn lap_extent(&self) -> Extent {
        layout::compute(self)
            .laps()
            .map_or_else(Extent::default, |laps| laps.table.extent())
    }

    /// Offers pointer events to the stopwatch laps divider before other window controls; yields
    /// while the alarm rings since any press silences it.
    pub fn divider_pointer(
        &mut self,
        position: (f64, f64),
        kind: &PointerEventKind,
    ) -> split_pane::Pointed {
        let Some(split) = self.laps_divider() else {
            // Not shown: nothing is on it, nothing holds it, and it has no
            // keys to keep.
            let redraw = self.laps_split.leave()
                | self.laps_split.release().redraw
                | self.laps_split.give_keys_back();
            return split_pane::Pointed {
                taken: false,
                redraw,
            };
        };
        if matches!(kind, PointerEventKind::Press { .. }) && self.clock_ringing() {
            return split_pane::Pointed::default();
        }
        let pointed = self.laps_split.pointer_at(&split, position, kind);
        if pointed.redraw {
            // A list made shorter shows fewer laps, and is never scrolled
            // past its end.
            self.clamp_scroll();
        }
        pointed
    }

    /// Handles divider keys before the window (F8 focuses, arrows resize); yields while the alarm
    /// rings since any key silences it.
    pub fn divider_key(&mut self, key: Key, control: bool) -> bool {
        if self.clock_ringing() {
            return false;
        }
        let Some(split) = self.laps_divider() else {
            self.laps_split.give_keys_back();
            return false;
        };
        let taken = split_pane::key_in_window(&mut [(&mut self.laps_split, &split)], key, control);
        if taken {
            self.clamp_scroll();
        }
        taken
    }

    fn laps_divider(&self) -> Option<Split> {
        layout::compute(self).split
    }

    pub fn scroll_by(&mut self, rows: isize) -> bool {
        // Over an open clock the wheel counts the part it is over; anywhere
        // else it leaves the window under it where it is.
        if let Some(layout) = self.picker_layout() {
            let Some((x, y)) = self.pointer else {
                return false;
            };
            let notches = i32::try_from(rows.signum()).unwrap_or(0);
            let response = self.picker.wheel(&layout, x, y, notches);
            return self.picked(response);
        }
        if self.tab != Tab::Stopwatch {
            return false;
        }
        let extent = self.lap_extent();
        self.scroll.scroll_by(rows, extent)
    }

    pub fn wheel(&mut self, wheel: Wheel) -> bool {
        if self.picker.is_open() {
            return self.scroll_by(wheel.distance(WHEEL_ROWS, f64::from(theme::lap_row_height())));
        }
        if self.tab == Tab::Countdown {
            let layout = layout::compute(self);
            if let (Some(setter), Some((x, y))) = (layout.setter(), self.pointer) {
                if setter.tree.scroll_at(x, y) == Some(Target::PresetThumb) {
                    return self.preset_scroll.wheel(
                        wheel,
                        usize::try_from(theme::button_height() + theme::GAP).unwrap_or(1),
                        1.0,
                        setter.preset_extent(),
                    );
                }
            }
            if self.pointer.is_some_and(|(x, y)| {
                layout.face_view.holds(x, y) || layout.grid_bar.track.holds(x, y)
            }) {
                return self.grid_scroll.wheel(
                    wheel,
                    usize::try_from(theme::FACE_MINIMUM).unwrap_or(1),
                    1.0,
                    layout.grid_extent,
                );
            }
            return false;
        }
        self.scroll_by(wheel.distance(WHEEL_ROWS, f64::from(theme::lap_row_height())))
    }

    fn clamp_scroll(&mut self) {
        let extent = self.lap_extent();
        self.scroll.clamp(extent);
        let layout = layout::compute(self);
        if self.tab == Tab::Countdown {
            self.grid_scroll.clamp(layout.grid_extent);
        }
        if let Some(setter) = layout.setter() {
            self.preset_scroll.clamp(setter.preset_extent());
        }
    }

    fn reveal_picked(&mut self) -> bool {
        if self.tab != Tab::Countdown {
            return false;
        }
        let layout = layout::compute(self);
        let row = self.picked / layout.grid_columns.max(1);
        let start = row.saturating_mul(layout.grid_row_height);
        self.grid_scroll
            .reveal(start, layout.grid_row_height, layout.grid_extent)
    }

    pub fn key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        let changed = self.key_inner(key, modifiers, typed);
        if changed {
            self.frozen_controls = None;
        }
        changed
    }

    fn key_inner(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        self.tab_chosen = true;
        if self.hushed() {
            return true;
        }
        // An open clock has every key, Escape and Enter included.
        if self.picker_layout().is_some() {
            let response = self.picker.key(key, modifiers, typed);
            return self.picked(response);
        }
        let (press, symbol) = seeddesk_app_widgets::commands::press(key, typed, modifiers);
        if let Some(c) = self
            .command_table()
            .matching(&press, symbol)
            .filter(|c| self.focus.is_none() || c.action >= 300)
        {
            let action = c.action;
            return self.run_table_command(action);
        }
        match self.focus {
            Some(Focus::Length) => return self.typed_key(key, modifiers, typed),
            Some(Focus::Name) => return self.typed_name_key(key, modifiers, typed),
            None => {}
        }
        match key {
            Key::Tab => false,
            // Space is the key that types a space, and with nothing being
            // typed it is the one this window is pressed with.
            Key::Enter => false,
            Key::Character if typed == Some(" ") => false,
            Key::Escape => false,
            Key::Left
            | Key::Right
            | Key::Up
            | Key::Down
            | Key::PageUp
            | Key::PageDown
            | Key::Home
            | Key::End => self.step(key),
            Key::Character if !modifiers.control && !modifiers.alt => self.shortcut(typed),
            Key::Character => false,
            // The window has no menu for the Menu key to open.
            Key::Backspace
            | Key::Delete
            | Key::F2
            | Key::F5
            | Key::F6
            | Key::F8
            | Key::Menu
            | Key::Space
            | Key::Plus
            | Key::Minus => false,
        }
    }

    /// Handles navigation keys per tab: scrolls laps on Stopwatch, or moves countdown selection in
    /// 2D grid order on Countdown (keeping Up/Down linear when all faces sit in a single row).
    fn step(&mut self, key: Key) -> bool {
        match self.tab {
            Tab::Stopwatch => {
                let extent = self.lap_extent();
                self.scroll.key(key, 1, extent).unwrap_or(false)
            }
            Tab::Countdown => {
                let count = self.session.countdowns.len();
                let columns = layout::compute(self).grid_columns.max(1);
                let rows = count.div_ceil(columns);
                let vertical = if rows > 1 {
                    isize::try_from(columns).unwrap_or(1)
                } else {
                    1
                };
                match key {
                    Key::Left => self.pick_by(-1),
                    Key::Right => self.pick_by(1),
                    Key::Up | Key::PageUp => {
                        if rows > 1 && self.picked < columns {
                            return false;
                        }
                        self.pick_by(-vertical)
                    }
                    Key::Down | Key::PageDown => {
                        if rows > 1 && self.picked / columns + 1 >= rows {
                            return false;
                        }
                        self.pick_by(vertical)
                    }
                    Key::Home => self.pick_by(isize::MIN / 2),
                    Key::End => self.pick_by(isize::MAX / 2),
                    _ => false,
                }
            }
        }
    }

    fn shortcut(&mut self, typed: Option<&str>) -> bool {
        let Some(typed) = typed else {
            return false;
        };
        match self.tab {
            Tab::Stopwatch => false,
            // On Countdown, only digits and `.` start typing directly into the
            // length field (every valid duration begins with one), so stray
            // letters like `l` never wipe the displayed duration.
            Tab::Countdown => {
                if typed.is_empty() || !typed.chars().all(|c| c.is_ascii_digit() || c == '.') {
                    return false;
                }
                self.focus = Some(Focus::Length);
                self.field.select_all();
                self.field.insert(typed);
                true
            }
        }
    }

    fn typed_key(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
        // Spaces belong to durations such as `1h 20m` while this field has focus.
        edit(&mut self.field, key, modifiers, typed)
    }

    /// One key while the countdown's name has the keys. Every change is the
    /// countdown's name at once, so its face says what is being typed.
    fn typed_name_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> bool {
        if edit(&mut self.name_field, key, modifiers, typed) {
            self.name_changed();
            return true;
        }
        false
    }

    fn name_changed(&mut self) -> bool {
        #[cfg(test)]
        crate::fixture::connect(self);
        self.queue_name();
        true
    }

    #[must_use]
    pub fn status(&self) -> Words {
        if let Some(words) = self.persistent_words() {
            return words;
        }
        self.said.or_else(|| {
            if self.picker.is_open() {
                return Words::quiet(crate::locale::text(
                    "Arrows or wheel adjust · Enter applies · Esc cancels",
                ));
            }
            let table = self.command_table();
            let key = |action, wanted| {
                table
                    .get(action)
                    .and_then(|c| c.shortcuts.iter().find(|s| s.key == wanted))
                    .map(|s| s.label())
                    .unwrap_or_default()
            };
            let space = key(0, seeddesk_app_widgets::commands::KeyName::Letter(' '));
            let lap = key(1, seeddesk_app_widgets::commands::KeyName::Letter('l'));
            let reset = key(2, seeddesk_app_widgets::commands::KeyName::Letter('r'));
            let enter = table
                .get(300)
                .or_else(|| table.get(0))
                .and_then(|c| {
                    c.shortcuts.iter().find(|s| {
                        s.key == seeddesk_app_widgets::commands::KeyName::Named(Key::Enter)
                    })
                })
                .map(|s| s.label())
                .unwrap_or_default();
            Words::quiet(match self.tab {
                Tab::Stopwatch => {
                    if self.session.stopwatch.is_running() {
                        crate::locale::message(
                            "{space} stops the clock · {lap} takes a lap",
                            &[("space", &(space).to_string()), ("lap", &(lap).to_string())],
                        )
                    } else if self.session.stopwatch.is_clear() {
                        crate::locale::message(
                            "{space} starts the clock",
                            &[("space", &(space).to_string())],
                        )
                    } else {
                        crate::locale::message(
                            "{space} goes on from here · {reset} clears it",
                            &[
                                ("space", &(space).to_string()),
                                ("reset", &(reset).to_string()),
                            ],
                        )
                    }
                }
                Tab::Countdown => match self.countdown() {
                    Countdown::Idle => crate::locale::message(
                        "Type a length of time and press {enter} · {hint}",
                        &[
                            ("enter", &(enter).to_string()),
                            ("hint", crate::locale::text(format::DURATION_HINT)),
                        ],
                    ),
                    Countdown::Running(_) => crate::locale::message(
                        "{space} holds the countdown · Add starts another beside it",
                        &[("space", &(space).to_string())],
                    ),
                    Countdown::Held(_) => crate::locale::message(
                        "{space} lets it go on",
                        &[("space", &(space).to_string())],
                    ),
                    Countdown::Ringing(_) => {
                        if self.clock_ringing() {
                            crate::locale::text("Alarm ringing · Press any key to silence")
                                .to_owned()
                        } else {
                            crate::locale::text("Again runs it once more · Clear resets it")
                                .to_owned()
                        }
                    }
                },
            })
        })
    }
}

fn edit(field: &mut Field, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> bool {
    if let Some(field_key) = text_field_key(key, typed, modifiers) {
        match field.key(field_key, modifiers) {
            Outcome::Edited => return true,
            // Clipboard Copy/Cut are handled upstream by shared text input before keys reach here.
            Outcome::Command(TextFieldCommand::Copy | TextFieldCommand::Cut) => return false,
            Outcome::Command(_) => return false,
            Outcome::Ignored => {}
        }
    }
    match typed {
        Some(text) if !modifiers.control && !modifiers.logo => field.insert(text),
        _ => false,
    }
}

/// What a window that opened onto countdowns that ran out without it says.
#[cfg(test)]
fn missed_sentence(missed: &[Missed], zone: &TimeZone) -> String {
    missed_notice(missed, zone).render()
}
fn missed_notice(missed: &[Missed], zone: &TimeZone) -> crate::locale::Notice {
    use crate::locale::{owned, Notice};
    match missed {
        [] => unreachable!("only missed countdowns have a notice"),
        [one] => {
            let time = format::time_of_day(one.at, zone);
            let name = model::label_of(&one.name);
            let duration = format::phrase_message(one.total);
            if name.len() > 4096 {
                Notice::with_detail(owned("A countdown ran out at {time} while this window was closed. It was set for {duration}.", &[("time", &time)], None).with_message_argument("duration", duration), name.into())
            } else {
                Notice::bounded(owned("{name} ran out at {time} while this window was closed. It was set for {duration}.", &[("name", name), ("time", &time)], None).with_message_argument("duration", duration))
            }
        }
        many if many.len() <= 8
            && many
                .iter()
                .map(|one| model::label_of(&one.name).len() + 64)
                .sum::<usize>()
                <= 3000 =>
        {
            let mut each = many.iter().map(|one| {
                owned(
                    "{name} at {time}",
                    &[
                        ("name", model::label_of(&one.name)),
                        ("time", &format::time_of_day(one.at, zone)),
                    ],
                    None,
                )
            });
            let first = each.next().expect("nonempty missed list");
            let list = each.fold(first, |first, last| {
                owned("{first}, {last}", &[], None)
                    .with_message_argument("first", first)
                    .with_message_argument("last", last)
            });
            Notice::bounded(
                owned(
                    "{count} countdowns ran out while this window was closed: {timers}.",
                    &[("count", &many.len().to_string())],
                    None,
                )
                .with_message_argument("timers", list),
            )
        }
        many => {
            let detail = many
                .iter()
                .map(|one| {
                    format!(
                        "{} · {}",
                        model::label_of(&one.name),
                        format::time_of_day(one.at, zone)
                    )
                })
                .collect::<Vec<_>>()
                .join("\n");
            Notice::with_detail(
                owned("missed.countdowns", &[], Some(many.len() as u64)),
                detail,
            )
        }
    }
}

impl App {
    /// Returns the open picker's layout below the length field, or `None` if closed or the length
    /// field is not on screen.
    pub fn picker_layout(&self) -> Option<date_picker::Layout> {
        if !self.picker.is_open() {
            return None;
        }
        let layout = layout::compute(self);
        let setter = layout.setter()?;
        Some(self.picker.layout(setter.field(), layout.window))
    }

    /// Opens the picker focused on `Focus::Length`, seeded from the field's duration or the timer's
    /// saved duration if unparseable.
    pub fn open_picker(&mut self) -> bool {
        if self.focus != Some(Focus::Length) {
            self.blur();
            self.focus = Some(Focus::Length);
        }
        let set = Value {
            date: date_picker::Date::FIRST,
            time: date_picker::Time::from_seconds(self.picked_timer().set / format::SECOND),
        };
        self.picker.open_from(&self.field, &format::Countdown, set);
        self.picker_unchanged = format::parse_duration(self.field.text()).is_some();
        self.buttons.cancel();
        true
    }

    /// Applies picker edits live to the length field; confirming without changes preserves the
    /// exact typed text.
    fn picked(&mut self, response: Response) -> bool {
        if response == Response::Changed {
            self.picker_unchanged = false;
        }
        if response != Response::Chosen || !self.picker_unchanged {
            self.picker
                .apply(response, &mut self.field, &format::Countdown);
        }
        if response.closed() {
            self.picker_unchanged = false;
        }
        response.redraw()
    }
}

impl seeddesk_app_widgets::field_input::Host for App {
    fn text_field(&self) -> Option<seeddesk_app_widgets::field_input::View<'_>> {
        // An open clock has the keys and the pointer.
        if self.picker_layout().is_some() {
            return None;
        }
        let layout = layout::compute(self);
        let setter = layout.setter()?;
        let focus = self.focus?;
        let area = setter.words(focus);
        let field = match focus {
            Focus::Length => &self.field,
            Focus::Name => &self.name_field,
        };
        Some(seeddesk_app_widgets::text_field_view!(
            field,
            &self.text,
            area,
            seeddesk_app_widgets::theme::text_size()
        ))
    }
    fn text_field_mut(&mut self) -> Option<&mut Field> {
        Some(match self.focus? {
            Focus::Length => &mut self.field,
            Focus::Name => &mut self.name_field,
        })
    }
    fn text_field_changed(&mut self) {
        if self.focus == Some(Focus::Name) {
            self.name_changed();
        }
    }
    fn focus_text_field_at(&mut self, x: f64, y: f64) -> bool {
        let layout = layout::compute(self);
        let Some(setter) = layout.setter() else {
            return false;
        };
        if self.picker.is_open() {
            return false;
        }
        let next = match setter.tree.hit(x, y) {
            Some(Target::Field) => Focus::Length,
            Some(Target::NameField) => Focus::Name,
            _ => return false,
        };
        if self.focus != Some(next) {
            self.blur();
            self.focus = Some(next);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn an_expired_timer_cannot_turn_the_hovered_hold_button_into_again() {
        let mut app = fixture::app("stable-countdown-meaning");
        app.show(Tab::Countdown);
        app.run_countdown(SECOND);
        let area = fixture::control_area(&app, Action::Countdown);
        point_at(&mut app, area);
        crate::fixture::advance(&mut app, 2 * SECOND);
        let controls = app.controls();
        assert_eq!(
            controls
                .iter()
                .find(|control| control.action == Action::Countdown)
                .unwrap()
                .label,
            "Hold"
        );
        app.press();
        app.release();
        assert!(
            app.countdown().is_ringing(),
            "the displayed Hold action never becomes a restart"
        );
        app.pointer_left();
        assert_eq!(
            app.controls()
                .iter()
                .find(|control| control.action == Action::Countdown)
                .unwrap()
                .label,
            "Again"
        );
    }

    #[test]
    fn another_timer_expiring_between_press_and_release_cannot_retarget_clear() {
        let mut app = fixture::app("stable-countdown-press");
        app.show(Tab::Countdown);
        app.run_countdown(60 * SECOND);
        app.add_countdown();
        app.run_countdown(SECOND);
        app.pick(0);
        let area = fixture::control_area(&app, Action::Clear);
        point_at(&mut app, area);
        app.press();
        crate::fixture::advance(&mut app, 2 * SECOND);
        assert_eq!(app.picked, 0);
        assert!(
            app.countdown_of(1).is_ringing(),
            "the alarm still arrives on time"
        );
        app.release();
        assert_eq!(app.countdown_of(0), Countdown::Idle);
        assert!(
            app.countdown_of(1).is_ringing(),
            "Clear stayed with its original timer"
        );
        app.pointer_left();
        assert_eq!(
            app.picked, 0,
            "the explicit Clear discards the old auto-pick"
        );
    }

    #[test]
    fn expiry_preserves_active_fields_and_a_blurred_duration_draft() {
        for focus in [Some(Focus::Length), Some(Focus::Name), None] {
            let mut app = fixture::app("expiry-edit");
            app.show(Tab::Countdown);
            app.run_countdown(60 * SECOND);
            app.add_countdown();
            app.run_countdown(SECOND);
            app.pick(0);
            app.field.set("37s");
            app.name_field.set("Tea draft");
            app.focus = focus;
            let field = app.field.clone();
            let name = app.name_field.clone();
            assert_eq!(
                crate::fixture::advance(&mut app, 2 * SECOND),
                super::TickDamage::Full
            );
            assert!(app.countdown_of(1).is_ringing());
            assert_eq!(crate::fixture::notes(&mut app).len(), 1);
            app.pointer_left();
            assert_eq!(app.picked, 0);
            assert_eq!(app.focus, focus);
            assert_eq!(app.field.text(), field.text());
            assert_eq!(app.name_field.text(), name.text());
            assert_eq!(app.field.caret(), field.caret());
            assert_eq!(app.name_field.caret(), name.caret());
        }
    }

    #[test]
    fn deferred_expiry_rechecks_a_draft_before_pointer_protection_ends() {
        let mut app = fixture::app("expiry-deferred-edit");
        app.show(Tab::Countdown);
        app.run_countdown(60 * SECOND);
        app.add_countdown();
        app.run_countdown(SECOND);
        app.pick(0);
        app.pointer_moved(20.0, 20.0);
        crate::fixture::advance(&mut app, 2 * SECOND);
        assert_eq!(app.picked, 0);
        app.field.set("37s");
        app.pointer_left();
        assert_eq!(app.picked, 0);
        assert_eq!(app.field.text(), "37s");
        app.run_countdown(37 * SECOND);
        app.pointer_moved(20.0, 20.0);
        app.pointer_left();
        assert_eq!(app.picked, 0, "Start discards the old expiry request");
    }

    #[test]
    fn editing_shortcuts_and_countdown_rows_share_the_command_table() {
        let mut app = fixture::app("command-context");
        app.show(Tab::Countdown);
        app.focus = Some(Focus::Length);
        app.field.set("30s");
        let enter = seeddesk_app_widgets::commands::press(Key::Enter, None, plain());
        assert_eq!(
            app.command_table()
                .matching(&enter.0, enter.1)
                .unwrap()
                .action,
            300
        );
        assert!(!app.command_table().get(0).unwrap().enabled);
        assert!(app.key(Key::Enter, plain(), None));
        assert!(app.focus.is_none());
        assert!(app.countdown().is_running());
        assert!(app.command_table().get(1000).unwrap().checked);
        assert!(app.run_table_command(1001));
        assert!(
            !app.run_table_command(1003),
            "a removed row cannot be invoked"
        );
    }

    #[test]
    fn the_length_clock_keeps_exact_typed_text_until_one_of_its_parts_is_turned() {
        let control = TextFieldModifiers {
            control: true,
            ..plain()
        };
        // Choosing the clock without turning it keeps what was typed, to the
        // millisecond, and whatever shape it was typed in.
        for typed in ["0:30.5", "0.5s", "5m"] {
            let mut app = fixture::app(&format!("picker-unchanged-{typed}"));
            app.show(Tab::Countdown);
            app.field.set(typed);
            assert!(app.open_picker());
            assert!(app.key(Key::Enter, plain(), None));
            assert!(!app.picker.is_open());
            assert_eq!(app.field.text(), typed);
        }
        // Turning a part writes the whole seconds the clock sets, Escape puts
        // the typed text back, and so does the field's own undo after Enter.
        let mut app = fixture::app("picker-changed");
        app.show(Tab::Countdown);
        app.field.set("0:30.5");
        assert!(app.open_picker());
        assert!(app.key(Key::Up, plain(), None));
        assert_eq!(app.field.text(), "1:00:30");
        assert!(app.key(Key::Escape, plain(), None));
        assert_eq!(app.field.text(), "0:30.5");
        assert!(app.open_picker());
        assert!(app.key(Key::Up, plain(), None));
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.field.text(), "1:00:30");
        assert_eq!(app.focus, Some(Focus::Length));
        assert!(app.key(Key::Character, control, Some("z")));
        assert_eq!(app.field.text(), "0:30.5");
        // Something the clock cannot read is replaced by the length it showed.
        app.field.set("soon");
        assert!(app.open_picker());
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.field.text(), "05:00");
    }

    use super::{
        Action, App, Focus, Key, Tab, Target, TickDamage, ADD, AGAIN, CLEAR, EXTEND, GO_ON, HOLD,
        LAP, PRESETS, RESET, START, STOP,
    };
    use crate::fixture::{self, click, point_at, AppearanceGuard};
    use crate::format::{MINUTE, SECOND};
    use crate::model::Countdown;
    use seeddesk_app_widgets::scroll_view::{ScrollView, Wheel};
    use seeddesk_ui::TextFieldModifiers;

    fn plain() -> TextFieldModifiers {
        TextFieldModifiers::default()
    }

    fn labels(app: &App) -> Vec<&'static str> {
        app.controls().iter().map(|control| control.label).collect()
    }

    fn press_space(app: &mut App) -> bool {
        app.key(Key::Character, plain(), Some(" "))
    }

    fn type_in(app: &mut App, text: &str) {
        for character in text.chars() {
            let typed = character.to_string();
            app.key(Key::Character, plain(), Some(&typed));
        }
    }

    #[test]
    fn the_three_buttons_never_move_and_only_ever_change_what_they_say() {
        let mut app = fixture::app("controls");
        assert_eq!(labels(&app), vec![START, LAP, RESET]);
        assert_eq!(
            app.controls().iter().map(|c| c.enabled).collect::<Vec<_>>(),
            vec![true, false, false],
            "there is no lap to take and nothing to clear yet"
        );

        app.act(Action::StartStop);
        assert_eq!(labels(&app), vec![STOP, LAP, RESET]);
        assert_eq!(
            app.controls().iter().map(|c| c.enabled).collect::<Vec<_>>(),
            vec![true, true, false],
            "reset stays disabled while the stopwatch is running"
        );

        app.now = 5 * SECOND;
        app.act(Action::StartStop);
        assert_eq!(
            labels(&app),
            vec![GO_ON, LAP, RESET],
            "a stopped clock with time on it goes on rather than starting"
        );
        assert_eq!(
            app.controls().iter().map(|c| c.enabled).collect::<Vec<_>>(),
            vec![true, false, true],
            "once stopped, reset becomes available again"
        );
    }

    #[test]
    fn the_clock_counts_between_the_two_moments_it_was_pressed_at() {
        let mut app = fixture::app("counting");
        app.now = 1_000;
        app.act(Action::StartStop);
        app.now = 4_500;
        assert_eq!(app.face_millis(), 3_500);
        assert_eq!(app.face_text(), "00:03", "whole seconds while running");
        app.act(Action::StartStop);
        app.now = 60_000;
        assert_eq!(app.face_millis(), 3_500, "and stops when it is stopped");
        assert_eq!(
            app.face_text(),
            "00:03.50",
            "hundredths appear once stopped"
        );
        assert_eq!(app.status().text, "Stopped at 00:03.50.");
    }

    #[test]
    fn every_preset_is_reachable_without_entering_the_status_bar() {
        use seeddesk_ui::appearance;
        for size in appearance::TextSize::CHECKED {
            let _guard = AppearanceGuard::with(|a| a.preferences.text_size = size);
            for wanted in [4, 5] {
                let mut app = fixture::app("preset-viewport");
                app.resized(520, 400);
                app.show(Tab::Countdown);
                app.scroll = ScrollView::at(9);
                let initial = crate::layout::compute(&app);
                let setter = initial.setter().unwrap();
                let fields = (setter.name_field(), setter.field());
                point_at(&mut app, setter.preset_view());
                app.wheel(seeddesk_app_widgets::scroll_view::Wheel::notches(100));
                let scrolled = crate::layout::compute(&app);
                let setter = scrolled.setter().unwrap();
                assert_eq!(fields, (setter.name_field(), setter.field()));
                assert_eq!(
                    app.scroll.offset(),
                    9,
                    "preset and lap offsets are independent"
                );
                let chip = setter.shown_chip(wanted);
                assert!(!chip.is_empty());
                assert!(chip.bottom() <= scrolled.status.y);
                point_at(&mut app, chip);
                assert_eq!(app.hovered(), Some(Target::Preset(wanted)));
                app.press();
                app.release();
                assert_eq!(app.countdown().total(), super::PRESETS[wanted].1);
                let status = crate::layout::compute(&app).status;
                point_at(&mut app, status);
                assert!(!matches!(app.hovered(), Some(Target::Preset(_))));
                app.resized(1200, 1000);
                assert_eq!(app.preset_scroll.offset(), 0);
            }
        }
    }

    #[test]
    fn a_lap_is_taken_where_the_face_read_and_brings_the_list_back_into_view() {
        let mut app = fixture::app("lapping");
        app.act(Action::StartStop);
        app.scroll = ScrollView::at(4);
        app.now = 2_340;
        assert!(app.act(Action::Lap));
        assert_eq!(app.session.stopwatch.laps, vec![2_340]);
        assert_eq!(app.scroll.offset(), 0);
        assert!(app.status().text.contains("Lap 1"));
        assert!(app.status().text.contains("00:02"));

        app.act(Action::StartStop);
        assert!(!app.act(Action::Lap), "a stopped clock has no lap to take");
    }

    #[test]
    fn a_countdown_is_started_from_what_was_typed_and_says_what_it_is_running() {
        let mut app = fixture::app("countdown-typed");
        app.tab = Tab::Countdown;
        app.now = 1_000;
        app.field.set("90s");
        assert!(app.act(Action::Countdown));
        assert_eq!(app.countdown(), Countdown::started(90 * SECOND, 1_000));
        assert_eq!(app.session.last_set, 90 * SECOND);
        assert_eq!(app.picked_timer().set, 90 * SECOND);
        assert_eq!(app.field.text(), "01:30", "written back the way it reads");
        assert!(app.status().text.contains("1 minute and 30 seconds"));
        assert!(app.status().text.starts_with("Countdown:"));
        assert_eq!(labels(&app), vec![HOLD, EXTEND, CLEAR, ADD]);
    }

    #[test]
    fn what_is_not_a_length_of_time_is_refused_out_loud_and_starts_nothing() {
        let mut app = fixture::app("countdown-refused");
        app.tab = Tab::Countdown;
        app.field.set("whenever");
        assert!(app.act(Action::Countdown));
        assert_eq!(app.countdown(), Countdown::Idle);
        let said = app.status();
        assert!(said.is_trouble(), "a refusal is drawn as one");
        assert!(said.text.contains("not a length of time"), "{}", said.text);

        app.field.set("40h");
        app.act(Action::Countdown);
        assert!(app.status().text.contains("at most a day"));
    }

    #[test]
    fn mouse_start_refuses_the_duration_captured_at_the_press() {
        let mut app = fixture::app("mouse-start-refused");
        app.tab = Tab::Countdown;
        let remembered = app.picked_timer().set;
        let last_set = app.session.last_set;
        for typed in ["whenever", "0", "40h"] {
            app.field.set(typed);
            let reason = app.start_total().unwrap_err();
            let start = crate::layout::compute(&app).controls[0].area;
            point_at(&mut app, start);
            assert!(app.press());
            assert!(app.release());
            assert_eq!(app.countdown(), Countdown::Idle);
            assert_eq!(app.field.text(), typed);
            assert_eq!(app.picked_timer().set, remembered);
            assert_eq!(app.session.last_set, last_set);
            assert!(app.status().is_trouble());
            assert_eq!(app.status().text, reason);
        }
        app.field.set("90s");
        let area = crate::layout::compute(&app).controls[0].area;
        click(&mut app, area);
        assert_eq!(app.countdown(), Countdown::started(90 * SECOND, app.now));
    }

    #[test]
    fn a_countdown_is_set_in_the_clock_beside_its_length() {
        use seeddesk_app_widgets::date_picker::{self, Unit};
        let mut app = fixture::app("countdown-picked");
        app.tab = Tab::Countdown;
        app.field.set("5:00");
        let field = crate::layout::compute(&app)
            .setter()
            .expect("the countdown's settings")
            .field();
        point_at(&mut app, date_picker::button(field));
        assert_eq!(app.hovered(), Some(Target::PickLength));
        app.press();
        app.release();
        assert!(app.picker.is_open(), "the button opens the clock");
        assert_eq!(app.focus, Some(Focus::Length));
        assert_eq!(app.picker.value().time.total_seconds(), 5 * 60);
        let more = app
            .picker_layout()
            .and_then(|picked| picked.segment(Unit::Minutes).map(|minutes| minutes.up))
            .expect("the minutes and the button counting them up");
        click(&mut app, more);
        assert_eq!(app.field.text(), "06:00", "the face's own form");
        app.key(Key::Tab, plain(), None);
        type_in(&mut app, "30");
        assert_eq!(app.field.text(), "06:30");
        assert!(app.key(Key::Enter, plain(), None));
        assert!(!app.picker.is_open());
        assert_eq!(
            app.countdown(),
            Countdown::Idle,
            "Enter put the clock away and started nothing"
        );
        app.key(Key::Enter, plain(), None);
        assert_eq!(app.countdown().total(), 6 * MINUTE + 30 * SECOND);
    }

    #[test]
    fn an_empty_line_opens_the_clock_at_the_length_this_countdown_is_set_for() {
        let mut app = fixture::app("countdown-picked-remembered");
        app.tab = Tab::Countdown;
        app.session.countdowns[0].set = 3 * MINUTE;
        app.field.set("");
        app.focus = Some(Focus::Length);
        let alt = TextFieldModifiers {
            alt: true,
            ..plain()
        };
        assert!(app.key(Key::Down, alt, None), "Alt+Down opens it");
        assert_eq!(app.picker.value().time.total_seconds(), 3 * 60);
        assert_eq!(
            app.field.text(),
            "",
            "and the line stays empty until a pick"
        );
        assert!(app.key(Key::Escape, plain(), None));
        assert!(!app.picker.is_open());
        assert_eq!(
            app.focus,
            Some(Focus::Length),
            "the first Escape is the clock's"
        );
    }

    #[test]
    fn an_empty_line_runs_the_length_this_countdown_is_set_for() {
        let mut app = fixture::app("countdown-remembered");
        app.tab = Tab::Countdown;
        app.session.countdowns[0].set = 3 * MINUTE;
        app.field.set("");
        assert!(app.act(Action::Countdown));
        assert_eq!(app.countdown().total(), 3 * MINUTE);
    }

    #[test]
    fn the_countdown_button_means_a_different_thing_in_each_state() {
        let mut app = fixture::app("countdown-states");
        app.tab = Tab::Countdown;
        app.now = 0;
        app.run_countdown(10 * SECOND);

        app.now = 4_000;
        assert!(app.act(Action::Countdown), "held");
        assert_eq!(app.countdown().remaining_at(999_999), 6 * SECOND);
        assert_eq!(labels(&app), vec![GO_ON, EXTEND, CLEAR, ADD]);

        app.now = 100_000;
        assert!(app.act(Action::Countdown), "and let go on again");
        assert!(app.countdown().is_running());

        app.now = 106_000;
        crate::fixture::advance(&mut app, 106_000);
        assert!(app.countdown().is_ringing());
        assert_eq!(labels(&app), vec![AGAIN, EXTEND, CLEAR, ADD]);
        assert!(app.act(Action::Countdown), "and run once more");
        assert!(app.countdown().is_running());
        assert_eq!(app.countdown().total(), 10 * SECOND);
    }

    #[test]
    fn another_minute_can_be_put_on_a_countdown_that_has_already_finished() {
        let mut app = fixture::app("countdown-extend");
        app.tab = Tab::Countdown;
        app.run_countdown(MINUTE);
        crate::fixture::advance(&mut app, 60_000);
        assert!(app.countdown().is_ringing());
        assert!(app.act(Action::Extend));
        assert!(app.countdown().is_running());
        assert_eq!(app.countdown().remaining_at(app.now), MINUTE);
    }

    #[test]
    fn entering_the_last_minute_repaints_controls_as_well_as_the_dial() {
        let mut app = fixture::app("countdown-accent-damage");
        app.tab = Tab::Countdown;
        app.run_countdown(2 * MINUTE);
        let accent = crate::layout::accent(&app);
        assert_eq!(
            crate::fixture::advance(&mut app, MINUTE - 1),
            TickDamage::Face
        );
        assert_eq!(crate::layout::accent(&app), accent);
        assert_eq!(crate::fixture::advance(&mut app, MINUTE), TickDamage::Full);
        assert_ne!(crate::layout::accent(&app), accent);
        assert_eq!(
            crate::fixture::advance(&mut app, MINUTE + 1),
            TickDamage::Face
        );
    }

    #[test]
    fn a_countdown_that_runs_out_says_when_and_stays_saying_it() {
        let mut app = fixture::app("countdown-finishes");
        app.tab = Tab::Countdown;
        app.now = 1_000;
        app.run_countdown(MINUTE);
        assert_eq!(
            crate::fixture::advance(&mut app, 31_000),
            TickDamage::Face,
            "a steady running countdown changes only its face"
        );
        assert_eq!(
            crate::fixture::advance(&mut app, 62_000),
            TickDamage::Full,
            "finishing changes the controls and status too"
        );
        assert_eq!(app.status().text, "Countdown finished at 00:01.");
        assert_eq!(app.face_text().chars().next(), Some('+'));
        assert_eq!(app.face_millis(), 1_000, "counting how long ago");
        assert!(app.note().starts_with("Finished at"));
        assert_eq!(app.detail(), "Started at 00:00");
    }

    #[test]
    fn the_lines_under_the_digits_say_when_a_countdown_started_and_ends() {
        let mut app = fixture::app("countdown-detail");
        app.tab = Tab::Countdown;
        assert_eq!(app.detail(), "", "nothing has started");
        app.now = (21 * 3_600 + 9 * 60) * 1_000;
        app.run_countdown(HOUR_AND_THREE_QUARTERS);
        assert_eq!(app.note(), "of 1 hour and 45 minutes");
        assert_eq!(app.detail(), "Started at 21:09 · ends at 22:54");
        app.now += 5 * MINUTE;
        app.act(Action::Countdown);
        assert_eq!(app.note(), "Held · of 1 hour and 45 minutes");
        assert_eq!(
            app.detail(),
            "Started at 21:09",
            "a held countdown ends nowhere yet"
        );
        app.now += 10 * MINUTE;
        app.act(Action::Countdown);
        assert_eq!(
            app.detail(),
            "Started at 21:09 · ends at 23:04",
            "ten minutes held are ten minutes later"
        );
        app.show(Tab::Stopwatch);
        assert_eq!(app.detail(), "", "the stopwatch has no such line");
        assert_eq!(app.title(), "");
    }

    const HOUR_AND_THREE_QUARTERS: u64 = 105 * MINUTE;

    #[test]
    fn the_second_line_says_the_same_thing_in_fewer_words_where_there_is_less_room() {
        let mut app = fixture::app("countdown-detail-room");
        app.tab = Tab::Countdown;
        app.now = (21 * 3_600 + 9 * 60) * 1_000;
        app.run_countdown(HOUR_AND_THREE_QUARTERS);
        let whole = app.detail();
        let wide = app.text.measure(&whole, crate::theme::small_text_size());
        assert_eq!(app.detail_within(wide), whole);
        let shorter = app.detail_within(wide - 1);
        assert_eq!(shorter, "Started 21:09 · ends 22:54");
        let short = app.text.measure(&shorter, crate::theme::small_text_size());
        assert!(short < wide);
        let end = app.detail_within(short - 1);
        assert_eq!(end, "ends 22:54", "the end is what a crowded window wants");
        assert!(app.text.measure(&end, crate::theme::small_text_size()) < short);
        assert_eq!(
            app.detail_within(10),
            "",
            "and past that nothing, rather than half a word and an ellipsis"
        );
        app.act(Action::Countdown);
        assert_eq!(
            app.detail_within(10),
            "",
            "a held countdown has no end to fall back on"
        );
    }

    #[test]
    fn a_muted_countdown_finishes_without_making_a_noise() {
        let mut app = fixture::app("countdown-muted");
        app.tab = Tab::Countdown;
        assert!(app.toggle_chime());
        assert!(app.session.muted);
        assert!(app.status().text.contains("chime is off"));
        app.run_countdown(MINUTE);
        crate::fixture::advance(&mut app, 60_000);
        assert!(app.countdown().is_ringing());
        assert!(!crate::fixture::ringing(&mut app));
    }

    #[test]
    fn pressing_the_chime_button_while_the_alarm_sounds_switches_the_chime_off() {
        let mut app = fixture::app("chime-while-ringing");
        app.tab = Tab::Countdown;
        app.run_countdown(MINUTE);
        crate::fixture::advance(&mut app, 60_000);
        crate::fixture::ring(&mut app);
        let chime = crate::layout::compute(&app).tabs.chime;
        point_at(&mut app, chime);
        assert_eq!(app.hovered(), Some(Target::Chime));
        app.press();
        assert!(app.release());
        assert!(
            app.session.muted,
            "the press meant the chime, not the noise"
        );
        assert!(!crate::fixture::ringing(&mut app));
        assert!(
            app.store.load().expect("a session").muted,
            "written at once"
        );
    }

    #[test]
    fn a_preset_chip_is_one_press_from_a_countdown() {
        let mut app = fixture::app("presets");
        app.tab = Tab::Countdown;
        let layout = crate::layout::compute(&app);
        let chip = layout.setter().expect("the settings").chip(4);
        let (label, total) = PRESETS[4];
        assert_eq!(label, "25 min");
        app.pointer_moved(f64::from(chip.x) + 2.0, f64::from(chip.centre_y()));
        assert_eq!(app.hovered(), Some(Target::Preset(4)));
        app.press();
        assert!(app.release());
        assert_eq!(app.countdown().total(), total);
    }

    #[test]
    fn the_space_key_presses_whichever_button_enter_would() {
        let mut app = fixture::app("space");
        assert!(press_space(&mut app));
        assert!(app.session.stopwatch.is_running());
        assert!(press_space(&mut app));
        assert!(!app.session.stopwatch.is_running());
        assert!(
            !app.key(Key::Character, plain(), Some("l")),
            "a stopped clock has no lap to take"
        );
        press_space(&mut app);
        assert!(app.key(Key::Character, plain(), Some("L")));
        assert_eq!(app.session.stopwatch.laps.len(), 1);
        assert!(
            !app.key(Key::Character, plain(), Some("r")),
            "R does not reset while the stopwatch is still running"
        );
        assert!(!app.session.stopwatch.is_clear());
        assert!(press_space(&mut app));
        assert!(app.key(Key::Character, plain(), Some("r")));
        assert!(app.session.stopwatch.is_clear());
    }

    #[test]
    fn tab_shows_the_other_half_of_this_app() {
        let mut app = fixture::app("tabbing");
        assert_eq!(app.tab, Tab::Stopwatch);
        assert!(app.key(Key::Tab, plain(), None));
        assert_eq!(app.tab, Tab::Countdown);
        assert!(app.key(Key::Tab, plain(), None));
        assert_eq!(app.tab, Tab::Stopwatch);
    }

    #[test]
    fn typing_a_digit_on_the_countdown_starts_typing_a_length_of_time() {
        let mut app = fixture::app("typing");
        app.tab = Tab::Countdown;
        assert_eq!(app.focus, None);
        assert!(app.key(Key::Character, plain(), Some("7")));
        assert_eq!(app.focus, Some(Focus::Length));
        assert_eq!(app.field.text(), "7");
        assert_eq!(
            app.face_millis(),
            7 * MINUTE,
            "the face shows what it would run"
        );

        assert!(app.key(Key::Character, plain(), Some("m")));
        assert_eq!(app.field.text(), "7m");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.countdown().total(), 7 * MINUTE);
        assert_eq!(app.focus, None, "and the keys go back to the window");
    }

    #[test]
    fn a_space_typed_into_a_length_of_time_is_a_space_rather_than_the_start_key() {
        let mut app = fixture::app("typing-space");
        app.tab = Tab::Countdown;
        app.focus = Some(Focus::Length);
        app.field.set("1h");
        assert!(press_space(&mut app));
        assert_eq!(app.field.text(), "1h ");
        assert_eq!(app.countdown(), Countdown::Idle, "nothing was started");
    }

    #[test]
    fn escape_puts_the_line_back_to_what_this_countdown_is_set_for() {
        let mut app = fixture::app("typing-escape");
        app.tab = Tab::Countdown;
        app.session.countdowns[0].set = 90 * SECOND;
        app.focus = Some(Focus::Length);
        app.field.set("nonsense");
        assert!(app.key(Key::Escape, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.field.text(), "01:30");
    }

    #[test]
    fn escape_takes_back_what_was_said_and_is_used_up_only_when_it_does() {
        let mut app = fixture::app("status-escape");
        app.focus = None;
        app.complain("The clock could not be written down.");
        assert!(app.status().is_trouble());
        assert!(app.key(Key::Escape, plain(), None), "the key is used up");
        assert_eq!(app.status().text, "Space starts the clock");
        assert!(
            !app.key(Key::Escape, plain(), None),
            "nothing was left to take back"
        );
        app.say("Lap 1 at 00:02.");
        assert!(app.show(Tab::Countdown));
        assert!(app.said.is_empty(), "the other tab says its own hint");
    }

    #[test]
    fn a_countdown_is_named_by_typing_into_its_name_line() {
        let mut app = fixture::app("naming");
        app.tab = Tab::Countdown;
        let layout = crate::layout::compute(&app);
        let name_field = layout.setter().expect("the settings").name_field();
        app.pointer_moved(
            f64::from(name_field.x) + 4.0,
            f64::from(name_field.centre_y()),
        );
        assert_eq!(app.hovered(), Some(Target::NameField));
        app.press();
        assert!(app.release());
        assert_eq!(app.focus, Some(Focus::Name));
        app.key(Key::Character, plain(), Some("a"));
        assert_eq!(
            app.name_field.text(),
            "aCountdown",
            "the caret went where the pointer was, at the left edge"
        );
        app.name_field.select_all();
        type_in(&mut app, "Green tea");
        assert_eq!(app.name_field.text(), "Green tea");
        assert_eq!(
            app.picked_timer().name,
            "Green tea",
            "the face says what is being typed"
        );
        assert_eq!(app.title(), "Green tea");
        assert!(press_space(&mut app), "a space in a name is a space");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(
            app.picked_timer().name,
            "Green tea",
            "and the space around it goes with the keys"
        );
        assert_eq!(
            app.store.load().expect("a session").countdowns[0].name,
            "Green tea"
        );
    }

    #[test]
    fn finishing_a_name_edit_keeps_the_typed_duration_for_start() {
        for finish in [Some(Key::Enter), Some(Key::Escape), Some(Key::Tab), None] {
            let mut app = fixture::app("naming-keeps-duration");
            app.show(Tab::Countdown);
            let layout = crate::layout::compute(&app);
            let setter = layout.setter().expect("the settings");
            click(&mut app, setter.field());
            assert_eq!(app.focus, Some(Focus::Length));
            let control = TextFieldModifiers {
                control: true,
                ..plain()
            };
            app.key(Key::Character, control, Some("a"));
            type_in(&mut app, "7m 30s");

            click(&mut app, setter.name_field());
            assert_eq!(app.focus, Some(Focus::Name));
            app.key(Key::Character, control, Some("a"));
            type_in(&mut app, " Green tea ");
            assert_eq!(app.field.text(), "7m 30s");

            if let Some(key) = finish {
                assert!(app.key(key, plain(), None));
                assert_eq!(app.field.text(), "7m 30s", "after {key:?}");
                assert_eq!(app.face_millis(), 7 * MINUTE + 30 * SECOND);
                assert_eq!(app.countdown(), Countdown::Idle);
            }

            // Clicking Start also finishes the name directly when no key
            // above gave focus back to the window or duration field.
            let layout = crate::layout::compute(&app);
            let start = layout
                .controls
                .iter()
                .find(|control| control.control.label == START)
                .expect("the Start button");
            point_at(&mut app, start.area);
            app.press();
            assert_eq!(app.field.text(), "7m 30s");
            assert!(app.release());
            assert_eq!(
                app.countdown(),
                Countdown::started(7 * MINUTE + 30 * SECOND, app.now)
            );
            assert_eq!(app.name_field.text(), "Green tea");
            let saved = app.store.load().expect("a saved countdown");
            assert_eq!(saved.countdowns[0].name, "Green tea");
            assert_eq!(saved.countdowns[0].set, 7 * MINUTE + 30 * SECOND);
        }
    }

    #[test]
    fn complete_names_keep_their_edit_history() {
        let mut app = fixture::app("naming-complete");
        app.tab = Tab::Countdown;
        app.focus = Some(Focus::Name);
        app.name_field.select_all();
        let long = "界🕰".repeat(700);
        assert!(app.name_field.insert(&long));
        app.name_changed();
        assert_eq!(app.name_field.text(), long);
        assert_eq!(app.picked_timer().name, long);
        assert!(app.name_field.undo());
        app.name_changed();
        assert_ne!(app.picked_timer().name, long);
        assert!(app.name_field.redo());
        app.name_changed();
        assert_eq!(app.picked_timer().name, long);
        app.blur();
        assert_eq!(app.store.load().unwrap().countdowns[0].name, long);
    }

    #[test]
    fn tab_in_the_name_line_moves_to_the_length_line() {
        let mut app = fixture::app("naming-tab");
        app.tab = Tab::Countdown;
        app.focus = Some(Focus::Name);
        assert!(app.key(Key::Tab, plain(), None));
        assert_eq!(app.focus, Some(Focus::Length));
        assert_eq!(app.tab, Tab::Countdown, "the tab stayed");
        assert!(app.field.has_selection(), "ready to be typed over");
    }

    #[test]
    fn the_add_button_puts_a_countdown_beside_the_others_and_the_next_thing_typed_is_its_length() {
        let mut app = fixture::app("adding");
        app.tab = Tab::Countdown;
        app.run_countdown(10 * MINUTE);
        crate::fixture::rename(&mut app, 0, "Pasta".to_owned());
        let layout = crate::layout::compute(&app);
        let (slot, add) = layout
            .controls
            .iter()
            .enumerate()
            .find(|(_, control)| control.control.label == ADD)
            .expect("the add button");
        assert!(add.control.enabled);
        point_at(&mut app, add.area);
        assert_eq!(app.hovered(), Some(Target::Control(slot)));
        app.press();
        assert!(app.release());
        assert_eq!(app.session.countdowns.len(), 2);
        assert_eq!(
            crate::layout::compute(&app).faces.len(),
            2,
            "both stand on the window at once"
        );
        assert_eq!(app.picked, 1, "the buttons turned to the new one");
        assert_eq!(app.title(), "Countdown");
        assert_eq!(app.countdown(), Countdown::Idle);
        assert_eq!(app.focus, Some(Focus::Length));
        assert!(app.status().text.starts_with("Added Countdown"));
        assert_eq!(
            app.field.text(),
            "10:00",
            "set for what was last run, until something else is typed"
        );
        assert!(
            app.session.countdowns[0].countdown.is_running(),
            "and the pasta is still on"
        );

        type_in(&mut app, "3");
        assert_eq!(app.field.text(), "3");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.countdown().total(), 3 * MINUTE);
        assert!(app.session.countdowns[0].countdown.is_running());
        assert!(app.session.countdowns[1].countdown.is_running());
        assert!(app.is_counting());
    }

    #[test]
    fn more_than_twelve_countdowns_stay_reachable_in_a_scrolling_grid() {
        let mut app = fixture::app("many-countdowns");
        app.resized(520, 400);
        for _ in 0..100 {
            assert!(app.add_countdown());
        }
        assert_eq!(app.session.countdowns.len(), 101);
        assert!(app.controls().iter().any(|c| c.label == ADD && c.enabled));
        let layout = crate::layout::compute(&app);
        assert!(layout.faces.len() < 12, "only visible rows have geometry");
        assert!(layout.faces.iter().any(|face| face.index == app.picked));
        let fixed = (layout.controls.clone(), layout.setter().unwrap().area);
        point_at(&mut app, layout.face_view);
        assert!(app.wheel(Wheel::notches(-1000)));
        let top = crate::layout::compute(&app);
        assert_eq!((top.controls.clone(), top.setter().unwrap().area), fixed);
        assert_eq!(top.faces[0].index, 0);
        assert!(app.pick(100));
        assert!(crate::layout::compute(&app)
            .faces
            .iter()
            .any(|face| face.index == 100));
    }

    #[test]
    fn pressing_a_face_turns_the_buttons_to_its_countdown() {
        let mut app = fixture::countdowns(
            "picking",
            &[("Pasta", Some(10 * MINUTE)), ("Tea", Some(3 * MINUTE))],
        );
        assert_eq!(app.picked, 1);
        let layout = crate::layout::compute(&app);
        let face = layout.faces[0];
        assert_eq!(face.index, 0);
        point_at(&mut app, face.clock);
        assert_eq!(app.hovered(), Some(Target::Tile(0)));
        app.press();
        assert!(app.release());
        assert_eq!(app.picked, 0);
        assert_eq!(app.title(), "Pasta");
        assert_eq!(app.field.text(), "10:00");
        assert_eq!(app.name_field.text(), "Pasta");
        assert_eq!(app.face_millis(), 10 * MINUTE);
        assert_eq!(labels(&app), vec![HOLD, EXTEND, CLEAR, ADD]);
        assert!(
            !app.release(),
            "pressing the same face again changes nothing"
        );
    }

    fn names(app: &App) -> Vec<&str> {
        app.session
            .countdowns
            .iter()
            .map(|timer| timer.name.as_str())
            .collect()
    }

    fn drag_face(app: &mut App, from: crate::geom::Rect, to: crate::geom::Rect) -> bool {
        point_at(app, from);
        app.press();
        point_at(app, to);
        app.release()
    }

    #[test]
    fn a_face_dropped_on_another_swaps_the_two_countdowns_places() {
        let mut app = fixture::countdowns(
            "swapping",
            &[
                ("Pasta", Some(10 * MINUTE)),
                ("Tea", Some(3 * MINUTE)),
                ("Eggs", None),
            ],
        );
        app.pick(1);
        let layout = crate::layout::compute(&app);
        let faces = [layout.faces[0], layout.faces[1], layout.faces[2]];

        point_at(&mut app, faces[0].clock);
        app.press();
        point_at(&mut app, faces[2].clock);
        assert_eq!(app.face_drag.onto(), Some(2), "it would land on the eggs");
        assert!(app.release());
        assert_eq!(names(&app), vec!["Eggs", "Tea", "Pasta"]);
        assert_eq!(app.countdown_of(0), Countdown::Idle);
        assert_eq!(
            app.countdown_of(2).total(),
            10 * MINUTE,
            "the pasta's clock went with it"
        );
        assert_eq!(app.picked, 1, "the buttons stay on the tea, which stayed");
        assert_eq!(app.status().text, "Pasta and Eggs swapped places.");
        assert_eq!(
            app.store
                .load()
                .expect("a session")
                .countdowns
                .iter()
                .map(|timer| timer.name.clone())
                .collect::<Vec<_>>(),
            vec!["Eggs", "Tea", "Pasta"],
            "written down"
        );

        assert!(drag_face(&mut app, faces[1].clock, faces[0].clock));
        assert_eq!(names(&app), vec!["Tea", "Eggs", "Pasta"]);
        assert_eq!(app.picked, 0, "the buttons went with the tea");
        assert_eq!(app.title(), "Tea");
        assert_eq!(app.field.text(), "03:00");
    }

    #[test]
    fn a_face_dropped_on_nothing_or_on_itself_moves_nothing_and_presses_nothing() {
        let mut app = fixture::countdowns("swapping-nowhere", &[("Pasta", None), ("Tea", None)]);
        app.pick(1);
        let layout = crate::layout::compute(&app);
        let (pasta, tea) = (layout.faces[0].clock, layout.faces[1].clock);
        let start = layout.controls[0].area;
        assert_eq!(app.controls()[0].label, START);

        assert!(drag_face(&mut app, pasta, start));
        assert_eq!(names(&app), vec!["Pasta", "Tea"]);
        assert_eq!(
            app.picked, 1,
            "a drag is not a press on the face it started on"
        );
        assert!(
            !app.countdown_of(0).is_set() && !app.countdown_of(1).is_set(),
            "nor on the button it ended on"
        );

        point_at(&mut app, pasta);
        app.press();
        point_at(&mut app, tea);
        point_at(&mut app, pasta);
        assert_eq!(app.face_drag.onto(), None, "not onto itself");
        assert!(app.release());
        assert_eq!(names(&app), vec!["Pasta", "Tea"]);
        assert_eq!(app.picked, 1);

        // The press took hold of the pasta; a countdown that stands in its
        // place by the time it is let go is not the one that moves.
        point_at(&mut app, pasta);
        app.press();
        point_at(&mut app, tea);
        assert_eq!(app.face_drag.onto(), Some(1));
        app.remove_countdown(0);
        app.add_countdown();
        assert!(app.release());
        assert_eq!(names(&app), vec!["Tea", "Countdown"]);
    }

    #[test]
    fn the_arrow_keys_walk_the_faces() {
        let mut app = fixture::app("picking-keys");
        app.tab = Tab::Countdown;
        app.add_countdown();
        app.add_countdown();
        app.focus = None;
        assert_eq!(app.picked, 2);
        assert!(app.key(Key::Up, plain(), None));
        assert_eq!(app.picked, 1);
        assert!(app.key(Key::Home, plain(), None));
        assert_eq!(app.picked, 0);
        assert!(!app.key(Key::Up, plain(), None), "nothing before the first");
        assert!(app.key(Key::End, plain(), None));
        assert_eq!(app.picked, 2);
        assert!(!app.key(Key::Down, plain(), None));
    }

    #[test]
    fn a_countdown_taken_away_is_gone_and_the_buttons_turn_to_a_neighbour() {
        let mut app = fixture::countdowns(
            "removing",
            &[("Pasta", None), ("Tea", Some(3 * MINUTE)), ("Eggs", None)],
        );
        app.pick(2);
        app.now = 30_000;
        let layout = crate::layout::compute(&app);
        let face = layout.faces[1];
        assert_eq!(face.index, 1);
        point_at(&mut app, face.remove);
        assert_eq!(app.hovered(), Some(Target::Remove(1)));
        app.press();
        assert!(app.release());
        assert_eq!(names(&app), vec!["Pasta", "Eggs"]);
        assert_eq!(app.picked, 1, "still turned to the eggs");
        assert_eq!(app.title(), "Eggs");
        assert_eq!(app.status().text, "Removed Tea with 02:30 to go.");
        assert_eq!(
            app.store.load().expect("a session").countdowns.len(),
            2,
            "written down"
        );

        assert!(app.remove_countdown(1));
        assert!(app.remove_countdown(0));
        assert_eq!(app.session.countdowns.len(), 1, "never none");
        assert_eq!(app.picked, 0);
        assert_eq!(app.status().text, "Removed Pasta.");
        assert!(!app.remove_countdown(7));
    }

    #[test]
    fn the_buttons_turn_to_whichever_countdown_just_rang() {
        let mut app = fixture::countdowns(
            "ringing-picks",
            &[("Pasta", Some(10 * MINUTE)), ("Tea", Some(3 * MINUTE))],
        );
        app.pick(0);
        assert_eq!(app.picked, 0);
        assert_eq!(crate::fixture::advance(&mut app, 181_000), TickDamage::Full);
        assert_eq!(app.picked, 1, "the tea rang");
        assert_eq!(app.status().text, "Tea finished at 00:03.");
        assert!(app.session.countdowns[1].countdown.is_ringing());
        assert!(app.session.countdowns[0].countdown.is_running());
        assert_eq!(labels(&app), vec![AGAIN, EXTEND, CLEAR, ADD]);
        assert!(app.act(Action::Clear));
        assert_eq!(app.status().text, "Tea cleared.");
        assert_eq!(app.countdown(), Countdown::Idle);
        assert_eq!(
            app.picked_timer().set,
            3 * MINUTE,
            "clearing keeps what it was set for"
        );
    }

    #[test]
    fn every_face_reads_its_own_countdown() {
        let mut app = fixture::app("faces");
        app.tab = Tab::Countdown;
        app.now = 0;
        crate::fixture::rename(&mut app, 0, "Pasta".to_owned());
        app.run_countdown(5 * MINUTE);
        app.add_countdown();
        app.session.countdowns[1].set = 2 * MINUTE;
        app.add_countdown();
        app.run_countdown(MINUTE);
        app.now = 30_000;
        app.act(Action::Countdown);
        app.add_countdown();
        app.run_countdown(10 * SECOND);
        crate::fixture::advance(&mut app, 45_000);
        app.pick(1);
        app.field.set("7m");
        let faces: Vec<(String, String, String, String)> = (0..4)
            .map(|index| {
                (
                    app.title_of(index),
                    app.face_text_of(index),
                    app.note_of(index),
                    app.detail_of(index),
                )
            })
            .collect();
        assert_eq!(
            faces,
            vec![
                (
                    "Pasta".to_owned(),
                    "04:15".to_owned(),
                    "of 5 minutes".to_owned(),
                    String::new(),
                ),
                (
                    "Countdown".to_owned(),
                    "07:00".to_owned(),
                    "Ready to count down".to_owned(),
                    String::new(),
                ),
                (
                    "Countdown 2".to_owned(),
                    "00:30".to_owned(),
                    "Held · of 1 minute".to_owned(),
                    String::new(),
                ),
                (
                    "Countdown 3".to_owned(),
                    "+00:05".to_owned(),
                    "Finished at 00:00".to_owned(),
                    "Started at 00:00".to_owned(),
                ),
            ],
            "the idle one the keys are on previews what is being typed; the others read their own clocks"
        );
    }

    #[test]
    fn the_lap_list_scrolls_by_rows_and_never_past_its_own_end() {
        let mut app = fixture::lapped("scrolling", 60);
        assert_eq!(app.scroll.offset(), 0);
        assert!(!app.scroll_by(-1), "there is nothing above the top");
        assert!(app.scroll_by(5));
        assert_eq!(app.scroll.offset(), 5);
        assert!(app.scroll_by(isize::MAX / 2));
        let furthest = app.scroll.offset();
        assert!(furthest > 0 && furthest < 60);
        assert!(!app.scroll_by(1), "and nothing below the end");
        assert!(app.scroll_by(isize::MIN / 2));
        assert_eq!(app.scroll.offset(), 0);
    }

    #[test]
    fn the_keys_scroll_the_lap_list_a_lap_a_page_and_to_either_end() {
        let mut app = fixture::lapped("scrolling-keys", 60);
        let extent = crate::layout::compute(&app)
            .laps()
            .expect("a list")
            .table
            .extent();
        assert!(!app.key(Key::Up, plain(), None), "nothing above the top");
        assert!(app.key(Key::Down, plain(), None));
        assert_eq!(app.scroll.offset(), 1, "a lap");
        assert!(app.key(Key::PageDown, plain(), None));
        assert_eq!(app.scroll.offset(), 1 + extent.viewport, "a page");
        assert!(app.key(Key::End, plain(), None));
        assert_eq!(app.scroll.offset(), extent.furthest(), "the oldest lap");
        assert!(!app.key(Key::Down, plain(), None), "nothing below the end");
        assert!(app.key(Key::PageUp, plain(), None));
        assert_eq!(app.scroll.offset(), extent.furthest() - extent.viewport);
        assert!(app.key(Key::Home, plain(), None));
        assert_eq!(app.scroll.offset(), 0, "the newest lap");
        assert_eq!(app.tab, Tab::Stopwatch, "and none of them changed the tab");
    }

    #[test]
    fn the_wheel_scrolls_the_lap_list_three_laps_a_notch_and_a_touchpad_as_far_as_it_went() {
        let mut app = fixture::lapped("scrolling-wheel", 60);
        assert!(app.wheel(Wheel::notches(2)));
        assert_eq!(app.scroll.offset(), 2 * super::WHEEL_ROWS);
        assert!(app.wheel(Wheel::notches(-1)));
        assert_eq!(app.scroll.offset(), super::WHEEL_ROWS);
        let lap = f64::from(crate::theme::lap_row_height());
        assert!(
            !app.wheel(Wheel::pixels(lap / 2.0)),
            "half a lap's stroke moves nothing"
        );
        assert!(app.wheel(Wheel::pixels(lap * 4.5)));
        assert_eq!(app.scroll.offset(), super::WHEEL_ROWS + 4, "whole laps");
        assert!(app.wheel(Wheel::notches(-100)));
        assert_eq!(app.scroll.offset(), 0, "and never past the top");

        app.show(Tab::Countdown);
        assert!(
            !app.wheel(Wheel::notches(1)),
            "the countdowns have no list to scroll"
        );
        assert_eq!(app.scroll.offset(), 0);
    }

    #[test]
    fn a_window_made_taller_never_leaves_the_list_scrolled_past_its_end() {
        let mut app = fixture::lapped("scrolling-resize", 30);
        app.scroll_by(isize::MAX / 2);
        let furthest = app.scroll.offset();
        app.resized(900, 1200);
        assert!(
            app.scroll.offset() < furthest,
            "there is more of the list in view now"
        );
        let layout = crate::layout::compute(&app);
        let laps = layout.laps().expect("a list");
        assert_eq!(app.scroll.offset(), laps.table.extent().furthest());
        assert!(laps
            .table
            .drawn()
            .all(|index| (1..=30).contains(&laps.number_of(index))));
    }

    #[test]
    fn the_thumb_carries_the_list_with_it() {
        let mut app = fixture::lapped("dragging", 80);
        let bar = crate::layout::compute(&app)
            .laps()
            .expect("a list")
            .table
            .bar;
        let start = f64::from(bar.thumb.centre_y());
        app.pointer_moved(f64::from(bar.thumb.x) + 1.0, start);
        assert_eq!(app.hovered(), Some(Target::Thumb));
        app.press();
        assert!(app.scroll.held());
        assert_eq!(
            app.scroll.offset(),
            0,
            "taking hold of the thumb moves nothing"
        );
        app.pointer_moved(
            f64::from(bar.thumb.x) + 1.0,
            start + f64::from(bar.track.height),
        );
        assert!(app.scroll.offset() > 0, "the list came with it");
        app.release();
        assert!(!app.scroll.held());
    }

    #[test]
    fn a_press_on_the_track_beside_the_thumb_takes_the_list_there_and_holds_it() {
        let mut app = fixture::lapped("track-press", 80);
        let layout = crate::layout::compute(&app);
        let laps = layout.laps().expect("a list");
        let furthest = laps.table.extent().furthest();
        assert_eq!(furthest, 80 - laps.table.visible);
        let track = laps.table.bar.track;
        let (x, y) = (f64::from(track.x) + 1.0, f64::from(track.bottom() - 2));
        app.pointer_moved(x, y);
        assert_eq!(app.hovered(), Some(Target::Thumb));
        assert!(app.press());
        assert_eq!(
            app.scroll.offset(),
            furthest,
            "the thumb came to the pointer, which is the end of the list"
        );
        app.pointer_moved(x, y - 1.0);
        assert_eq!(
            app.scroll.offset(),
            furthest,
            "and is held where it was brought, rather than jumping again"
        );
        app.pointer_moved(x, f64::from(track.y));
        assert!(
            app.scroll.offset() < furthest,
            "the held thumb follows the pointer"
        );
        app.release();
        assert!(!app.scroll.held());
    }

    #[test]
    fn the_first_press_on_a_ringing_alarm_only_silences_it() {
        let mut app = fixture::app("hush");
        app.tab = Tab::Countdown;
        app.run_countdown(MINUTE);
        crate::fixture::advance(&mut app, 60_000);
        // No chime process runs in unit tests, so force ringing state directly to test
        // press-to-silence behavior.
        crate::fixture::ring(&mut app);
        assert!(crate::fixture::ringing(&mut app));
        assert!(press_space(&mut app));
        assert!(!crate::fixture::ringing(&mut app));
        assert!(app.status().text.starts_with("Quiet"));
        assert!(
            app.countdown().is_ringing(),
            "and the countdown is still finished"
        );
    }

    #[test]
    fn what_the_window_says_when_nothing_has_happened_says_what_to_do_next() {
        let mut app = fixture::app("status");
        assert_eq!(app.status().text, "Space starts the clock");
        app.act(Action::StartStop);
        assert!(app.status().text.contains("Counting"));
        app.said.clear();
        assert!(app.status().text.contains("L takes a lap"));
        app.tab = Tab::Countdown;
        app.said.clear();
        assert!(app.status().text.contains("Type a length of time"));
    }

    #[test]
    fn a_clock_that_is_running_is_what_asks_to_be_drawn_again() {
        let mut app = fixture::app("counting-redraw");
        assert!(!app.is_counting());
        assert_eq!(
            crate::fixture::advance(&mut app, 1_000),
            TickDamage::None,
            "a window with nothing running sits still"
        );
        app.act(Action::StartStop);
        assert!(app.is_counting());
        assert_eq!(crate::fixture::advance(&mut app, 2_000), TickDamage::Face);
    }

    #[test]
    fn everything_that_changes_the_clock_writes_it_down() {
        let mut app = fixture::app("remembering");
        app.act(Action::StartStop);
        app.now = 3_000;
        app.act(Action::Lap);
        let written = app.store.load().expect("a written session");
        assert!(written.stopwatch.is_running());
        assert_eq!(written.stopwatch.laps, vec![3_000]);

        app.tab = Tab::Countdown;
        app.run_countdown(2 * MINUTE);
        let written = app.store.load().expect("a written session");
        assert_eq!(written.countdowns[0].countdown.total(), 2 * MINUTE);
        assert_eq!(written.countdowns[0].set, 2 * MINUTE);
        assert_eq!(written.last_set, 2 * MINUTE);
    }

    #[test]
    fn a_countdown_missed_while_the_window_was_shut_is_the_first_thing_it_says() {
        let app = fixture::reopened("missed", 5 * MINUTE, 1_000);
        assert_eq!(app.tab, Tab::Countdown, "on the tab it happened on");
        assert_eq!(
            app.status().text,
            "Countdown ran out at 00:00 while this window was closed. It was set for 5 minutes."
        );
        assert!(app.countdown().is_ringing(), "turned to the one that rang");
        assert!(
            app.session.missed.is_empty(),
            "and it is said once rather than every time"
        );
        assert!(
            app.store.load().expect("a session").missed.is_empty(),
            "which is written down before the window can be closed again"
        );
    }

    #[test]
    fn several_missed_countdowns_are_said_in_one_breath() {
        let sentence = super::missed_sentence(
            &[
                crate::model::Missed {
                    name: "Pasta".to_owned(),
                    total: MINUTE,
                    at: 60_000,
                },
                crate::model::Missed {
                    name: String::new(),
                    total: MINUTE,
                    at: 120_000,
                },
            ],
            &seeddesk_app_services::localtime::TimeZone::utc(),
        );
        assert_eq!(
            sentence,
            "2 countdowns ran out while this window was closed: Pasta at 00:01, Countdown at 00:02."
        );
    }
    #[test]
    fn a_muted_countdown_posts_once_and_running_it_again_is_a_new_alarm() {
        let mut app = fixture::app("desktop-countdown");
        app.session.muted = true;
        app.run_countdown(MINUTE);
        crate::fixture::advance(&mut app, MINUTE);
        let first = crate::fixture::notes(&mut app);
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].1.summary, "Countdown finished");
        crate::fixture::advance(&mut app, MINUTE + SECOND);
        assert!(
            crate::fixture::notes(&mut app).is_empty(),
            "an already finished countdown stays quiet"
        );
        app.act(Action::Countdown);
        crate::fixture::advance(&mut app, 2 * MINUTE + SECOND);
        let second = crate::fixture::notes(&mut app);
        assert_eq!(second.len(), 1);
        assert_ne!(second[0].0, first[0].0, "each run has its own deadline");
    }
    #[test]
    fn the_lap_button_and_repeated_l_key_record_past_five_hundred() {
        let mut app = fixture::app("long-lap-run");
        app.act(Action::StartStop);
        for number in 1..=610 {
            app.now = number * 1_000;
            if number % 2 == 0 {
                assert!(app.act(Action::Lap));
            } else {
                assert!(app.key(Key::Character, plain(), Some("l")));
            }
        }
        assert_eq!(app.session.stopwatch.laps.len(), 610);
        assert_eq!(app.session.stopwatch.laps[500], 501_000);
        assert_eq!(app.session.stopwatch.laps[609], 610_000);
        let loaded = app.store.load().expect("saved laps");
        assert_eq!(loaded.stopwatch.laps, app.session.stopwatch.laps);
        app.act(Action::StartStop);
        assert!(!app.act(Action::Lap));
        app.act(Action::Reset);
        assert!(app.session.stopwatch.laps.is_empty());
    }

    #[test]
    fn enter_in_length_field_behaves_across_all_countdown_states() {
        let mut app = fixture::app("enter-length-states");
        app.show(Tab::Countdown);

        // Idle + edited: starts with the new duration and blurs.
        app.focus = Some(Focus::Length);
        app.field.set("90s");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.countdown().total(), 90 * SECOND);

        // Running + untouched: blurs without restarting or changing deadline.
        let before = app.countdown();
        app.now = 10 * SECOND;
        app.focus = Some(Focus::Length);
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(
            app.countdown(),
            before,
            "Enter on an untouched running length field must not restart the countdown"
        );

        // Running + invalid: keeps focus, complains, and keeps running timer intact.
        app.focus = Some(Focus::Length);
        app.field.set("oops");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, Some(Focus::Length));
        assert!(app.status().is_trouble());
        assert_eq!(app.countdown(), before);

        // Running + edited: restarts immediately with the typed duration.
        app.field.set("2m");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.countdown().total(), 2 * MINUTE);

        // Held + untouched: blurs without resuming; Held + edited: starts new duration.
        app.act(Action::Countdown);
        assert!(app.countdown().is_held());
        let held = app.countdown();
        app.focus = Some(Focus::Length);
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.countdown(), held);
        app.focus = Some(Focus::Length);
        app.field.set("3m");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.countdown().total(), 3 * MINUTE);

        // Ringing + untouched restarts with typed/remembered duration; Ringing + edited sets new.
        assert!(app.toggle_chime());
        let expire_one = app.now + 3 * MINUTE;
        crate::fixture::advance(&mut app, expire_one);
        assert!(app.countdown().is_ringing());
        app.focus = Some(Focus::Length);
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.countdown().total(), 3 * MINUTE);
        let expire_two = app.now + 3 * MINUTE;
        crate::fixture::advance(&mut app, expire_two);
        app.focus = Some(Focus::Length);
        app.field.set("45s");
        assert!(app.key(Key::Enter, plain(), None));
        assert_eq!(app.focus, None);
        assert_eq!(app.countdown().total(), 45 * SECOND);
    }

    #[test]
    fn keyboard_shortcuts_grid_arrows_and_countdown_digit_filtering() {
        let ctrl = TextFieldModifiers {
            control: true,
            ..plain()
        };
        let shift = TextFieldModifiers {
            shift: true,
            ..plain()
        };

        // Ctrl+R does not reset a stopped stopwatch; plain r still resets.
        let mut app = fixture::app("keyboard-shortcuts");
        app.act(Action::StartStop);
        app.now = 2_340;
        app.act(Action::Lap);
        assert_eq!(app.status().text, "Lap 1 at 00:02.34.");
        app.act(Action::StartStop);
        assert!(!app.key(Key::Character, ctrl, Some("r")));
        assert!(!app.session.stopwatch.is_clear());
        assert!(app.key(Key::Character, plain(), Some("r")));
        assert!(app.session.stopwatch.is_clear());

        // Ctrl+M toggles chime.
        assert!(!app.session.muted);
        assert!(app.key(Key::Character, ctrl, Some("m")));
        assert!(app.session.muted);
        assert!(app.key(Key::Character, ctrl, Some("m")));
        assert!(!app.session.muted);

        // Switch to Countdown; stray letters and Ctrl+digit do not wipe the length field.
        app.show(Tab::Countdown);
        let original = app.field.text().to_owned();
        assert!(!app.key(Key::Character, plain(), Some("l")));
        assert!(!app.key(Key::Character, plain(), Some("a")));
        assert!(!app.key(Key::Character, ctrl, Some("5")));
        assert_eq!(app.focus, None);
        assert_eq!(app.field.text(), original);

        // Leading `.` or digit still enters the length field.
        assert!(app.key(Key::Character, plain(), Some(".")));
        assert_eq!(app.focus, Some(Focus::Length));
        assert_eq!(app.field.text(), ".");

        // Shift+Tab in Length moves focus back to Name.
        assert!(app.key(Key::Tab, shift, None));
        assert_eq!(app.focus, Some(Focus::Name));
        assert!(app.key(Key::Escape, plain(), None));
        assert_eq!(app.focus, None);

        // F2 focuses Name.
        assert!(app.key(Key::F2, plain(), None));
        assert_eq!(app.focus, Some(Focus::Name));
        assert!(app.key(Key::Escape, plain(), None));

        // Ctrl+N adds a countdown; build a 6-tile (3x2) grid and test 2D arrow navigation.
        assert!(app.key(Key::Character, ctrl, Some("n")));
        assert_eq!(app.session.countdowns.len(), 2);
        for _ in 2..6 {
            app.add_countdown();
        }
        app.focus = None;
        app.resized(820, 620);
        assert_eq!(crate::layout::compute(&app).grid_columns, 3);
        app.pick(0);
        assert!(app.key(Key::Right, plain(), None));
        assert_eq!(app.picked, 1);
        assert!(app.key(Key::Down, plain(), None));
        assert_eq!(app.picked, 4, "Down jumps by one full row (3 columns)");
        assert!(!app.key(Key::Down, plain(), None), "bottom row stops");
        assert!(app.key(Key::Left, plain(), None));
        assert_eq!(app.picked, 3);
        assert!(app.key(Key::Up, plain(), None));
        assert_eq!(app.picked, 0);
        assert!(!app.key(Key::Up, plain(), None), "top row stops");
    }

    #[test]
    fn picker_hint_and_ringing_vs_silenced_status_lines() {
        let mut app = fixture::app("status-hints");
        app.show(Tab::Countdown);
        assert!(app.open_picker());
        assert_eq!(
            app.status().text,
            "Arrows or wheel adjust · Enter applies · Esc cancels"
        );
        assert!(app.key(Key::Escape, plain(), None));

        app.run_countdown(MINUTE);
        crate::fixture::advance(&mut app, MINUTE);
        app.said.clear();
        crate::fixture::ring(&mut app);
        assert_eq!(
            app.status().text,
            "Alarm ringing · Press any key to silence"
        );

        app.hushed();
        app.said.clear();
        assert_eq!(
            app.status().text,
            "Again runs it once more · Clear resets it"
        );
    }

    #[test]
    fn large_text_at_minimum_size_keeps_setter_fields_usable_and_ticks_visible() {
        use seeddesk_ui::appearance;
        let _guard = AppearanceGuard::with(|a| {
            a.preferences.text_size = appearance::TextSize::from_percent(130)
        });
        let mut app = fixture::app("large-text-layout");
        app.show(Tab::Countdown);
        let default_layout = crate::layout::compute(&app);
        assert!(
            default_layout.faces[0].ticks,
            "dial ticks remain visible at 820x620 even at 130% text size"
        );

        app.resized(520, 400);
        let compact = crate::layout::compute(&app);
        let setter = compact.setter().unwrap();
        assert!(
            setter.name_field().width >= 110,
            "name field stays usable: {:?}",
            setter.name_field()
        );
        assert!(
            setter.field().width >= 120,
            "length field stays usable: {:?}",
            setter.field()
        );
        assert!(
            setter.name_field().right() <= setter.field().x,
            "name and length fields do not overlap"
        );
    }
}

#[path = "commands.rs"]
mod commands;
