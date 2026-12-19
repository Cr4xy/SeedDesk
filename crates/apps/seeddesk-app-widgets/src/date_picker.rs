//! Date/time picker widget: each field keeps one Picker and shares a single Picker::layout() across
//! paint, press, and inspect.
//! While open, Picker::key() consumes all keys (Escape restores prior text) and wheel scrolls the
//! viewport when clipped instead of stepping month/clock.

mod inspect;
mod layout;
mod paint;
mod value;

pub use inspect::{inspect_button, BUTTON_DEFINITION, PICKER_DEFINITION};
pub use layout::{content_size, first_cell, units, Layout, Segment, Target, Unit};
pub use paint::{button, button_text_area, paint_button, BUTTON_DRAW, DRAW};
pub use value::{
    first_weekday, first_weekday_from, Date, Kind, Time, Value, Weekday, Writing,
    FIRST_WEEKDAY_VARIABLE, FIRST_YEAR, LAST_YEAR,
};

use crate::controls::{ButtonEdge, ButtonStyle, FieldStyle, Look};
use crate::field::Field;
use crate::geom::Rect;
use crate::keys::Key;
use crate::popover::{self, PopoverStyle, Press};
use crate::scroll_view::{ScrollView, Wheel};
use crate::scrollbar::{Axis, Scrollbar};
use crate::theme;
use seeddesk_ui::TextFieldModifiers;
use std::borrow::Cow;
use std::cell::Cell;

fn calendar_civil(day: Date) -> crate::regional::Civil {
    crate::regional::Civil {
        year: day.year() as i32,
        month: day.month() as u8,
        day: day.day() as u8,
        hour: 0,
        minute: 0,
        second: 0,
    }
}

/// Visual style for the picker: standard() opens a shadowed rounded popover, while bevelled() draws
/// a square bevelled panel like bevelled question dialogs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PickerStyle {
    pub popover: PopoverStyle,
    /// Whether the panel is square and stands out of the window on a bevel,
    /// as a bevelled window's questions do, rather than the pop-over's
    /// rounded one with its shadow.
    pub bevelled: bool,
    /// **Today**.
    pub button: ButtonStyle,
    /// The arrows turning the month and the buttons counting the clock,
    /// which wear this face only under the pointer.
    pub quiet: ButtonStyle,
    /// The box each part of the clock stands in.
    pub field: FieldStyle,
}

impl PickerStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            popover: PopoverStyle::standard(),
            bevelled: false,
            button: ButtonStyle::standard(Look::Plain),
            quiet: ButtonStyle {
                edge: ButtonEdge::Flat {
                    radius: theme::role_radius(),
                },
                ..ButtonStyle::standard(Look::Plain)
            },
            field: FieldStyle::standard(),
        }
    }

    #[must_use]
    pub fn bevelled() -> Self {
        let standard = Self::standard();
        Self {
            popover: PopoverStyle {
                radius: seeddesk_ui::appearance::theme::with(|t| {
                    t.shape.widgets.date_picker_radius
                }),
                shadow: false,
                padding: standard.popover.padding + theme::bevel_depth(),
                ..standard.popover
            },
            bevelled: true,
            button: ButtonStyle::bevelled(Look::Plain),
            quiet: ButtonStyle::bevelled(Look::Plain),
            field: FieldStyle {
                sunken: Some(theme::bevel()),
                ..FieldStyle::standard()
            },
        }
    }
}

impl Default for PickerStyle {
    fn default() -> Self {
        Self::standard()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Words {
    /// The months, January first, as a calendar's title names them.
    pub months: [String; 12],
    /// The days of the week, Monday first, as short as a calendar's column
    /// is narrow.
    pub weekdays: [String; 7],
    /// The same days written out in full, for **Point at...**.
    pub days: [String; 7],
    pub today: String,
    pub previous_month: String,
    pub next_month: String,
    pub hours: String,
    pub minutes: String,
    pub seconds: String,
    /// What the buttons above and below a part of the clock do to it, after
    /// the part's name: "Hours: one more", "Minutes: one less".
    pub increase: String,
    pub decrease: String,
    pub calendar: String,
    pub clock: String,
    pub calendar_and_clock: String,
    pub choose_date: String,
    pub choose_time: String,
}

impl Words {
    #[must_use]
    pub fn for_preferences(preferences: &crate::regional::Preferences) -> Self {
        let mut words = Self::english();
        if let Ok(months) = preferences.month_names().try_into() {
            words.months = months;
        }
        for (index, name) in preferences.weekdays().into_iter().enumerate() {
            let day = (usize::from(preferences.first_day()) + index) % 7;
            words.weekdays[day] = name;
            words.days[day] = preferences.named_date(
                crate::regional::Civil {
                    day: (day + 1) as u8,
                    ..crate::regional::Civil::EXAMPLE
                },
                crate::regional::DateStyle::FullWeekday,
            );
        }
        for (word, english) in [
            (&mut words.today, "Today"),
            (&mut words.previous_month, "Previous month"),
            (&mut words.next_month, "Next month"),
            (&mut words.hours, "Hours"),
            (&mut words.minutes, "Minutes"),
            (&mut words.seconds, "Seconds"),
            (&mut words.increase, "one more"),
            (&mut words.decrease, "one less"),
            (&mut words.calendar, "Calendar"),
            (&mut words.clock, "Clock"),
            (&mut words.calendar_and_clock, "Calendar and clock"),
            (&mut words.choose_date, "Choose a date"),
            (&mut words.choose_time, "Choose a time"),
        ] {
            *word = crate::localization::CATALOG
                .static_text(preferences.language, english)
                .to_owned();
        }
        words
    }

    #[must_use]
    pub fn english() -> Self {
        let owned = |words: &[&str]| {
            words
                .iter()
                .map(|word| (*word).to_owned())
                .collect::<Vec<_>>()
        };
        Self {
            months: owned(&crate::localtime::MONTH_NAMES)
                .try_into()
                .unwrap_or_else(|_| unreachable!("twelve months")),
            weekdays: owned(&["Mo", "Tu", "We", "Th", "Fr", "Sa", "Su"])
                .try_into()
                .unwrap_or_else(|_| unreachable!("seven days")),
            days: owned(&crate::localtime::WEEKDAY_NAMES)
                .try_into()
                .unwrap_or_else(|_| unreachable!("seven days")),
            today: "Today".to_owned(),
            previous_month: "Previous month".to_owned(),
            next_month: "Next month".to_owned(),
            hours: "Hours".to_owned(),
            minutes: "Minutes".to_owned(),
            seconds: "Seconds".to_owned(),
            increase: "one more".to_owned(),
            decrease: "one less".to_owned(),
            calendar: "Calendar".to_owned(),
            clock: "Clock".to_owned(),
            calendar_and_clock: "Calendar and clock".to_owned(),
            choose_date: "Choose a date".to_owned(),
            choose_time: "Choose a time".to_owned(),
        }
    }

    #[must_use]
    pub fn month_title(&self, shown: Date) -> String {
        format!("{} {}", self.month(shown), shown.year())
    }

    /// One day as **Point at...** names it: `Sunday, 4 October 2026`.
    #[must_use]
    pub fn day_name(&self, day: Date) -> String {
        let preferences = crate::regional::preferences();
        if preferences.region.is_some() {
            let civil = calendar_civil(day);
            return preferences
                .named_date(civil, crate::regional::DateStyle::LongDate)
                .replacen(
                    &preferences.named_date(civil, crate::regional::DateStyle::Month),
                    self.month(day),
                    1,
                )
                .replacen(
                    &preferences.named_date(civil, crate::regional::DateStyle::FullWeekday),
                    &self.days[day.weekday().index()],
                    1,
                );
        }
        format!(
            "{}, {} {} {}",
            self.days[day.weekday().index()],
            day.day(),
            self.month(day),
            day.year()
        )
    }

    fn month(&self, day: Date) -> &str {
        usize::try_from(day.month())
            .ok()
            .and_then(|month| self.months.get(month.checked_sub(1)?))
            .map_or("", String::as_str)
    }

    #[must_use]
    pub fn unit(&self, unit: Unit) -> &str {
        match unit {
            Unit::Hours => &self.hours,
            Unit::Minutes => &self.minutes,
            Unit::Seconds => &self.seconds,
        }
    }

    #[must_use]
    pub fn picker(&self, kind: Kind) -> &str {
        match kind {
            Kind::Date => &self.calendar,
            Kind::DateTime { .. } => &self.calendar_and_clock,
            Kind::Time { .. } | Kind::Length { .. } => &self.clock,
        }
    }

    #[must_use]
    pub fn choose(&self, kind: Kind) -> &str {
        if kind.has_date() {
            &self.choose_date
        } else {
            &self.choose_time
        }
    }
}

impl Default for Words {
    fn default() -> Self {
        Self::english()
    }
}

/// Which part of an open picker has the keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Days,
    Today,
    Unit(Unit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Response {
    /// The picker is not open, or the press was not on it: the window's own
    /// to act on.
    Ignored,
    /// The picker took it and nothing changed.
    Kept,
    /// What it shows moved — the month, the day the keys are on, which part
    /// has the keys — without changing its value: draw it again.
    Moved,
    /// Its value changed and it stays open: write it into the field.
    Changed,
    /// It went away with its value chosen: write it into the field.
    Chosen,
    /// It went away keeping the value the field already says.
    Closed,
    /// It went away and the field goes back to what it said before the
    /// picker opened: Escape.
    Cancelled,
}

impl Response {
    #[must_use]
    pub const fn taken(self) -> bool {
        !matches!(self, Self::Ignored)
    }

    #[must_use]
    pub const fn redraw(self) -> bool {
        !matches!(self, Self::Ignored | Self::Kept)
    }

    #[must_use]
    pub const fn closed(self) -> bool {
        matches!(self, Self::Chosen | Self::Closed | Self::Cancelled)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Scroll {
    across: ScrollView,
    down: ScrollView,
}

#[derive(Clone, Debug)]
pub struct Picker {
    kind: Kind,
    first: Option<Weekday>,
    words: Option<Words>,
    style: PickerStyle,
    open: bool,
    value: Value,
    /// The value it opened at and what its field said then, for Escape.
    opened: Value,
    opened_text: Option<String>,
    /// The first day of the month the calendar shows, and the day the keys
    /// are on in it.
    shown: Date,
    focus: Date,
    today: Date,
    part: Part,
    /// A digit typed into a part of the clock that a second one may follow.
    typed: Option<u32>,
    hovered: Option<Target>,
    held: Option<Target>,
    /// How far it is scrolled. Every layout keeps the offset it shows here,
    /// so the keys bring what they move to into view from where the person
    /// sees it, moving it as little as they can.
    scroll: Cell<Scroll>,
    /// Whether its layout brings the part with the keys into view: once the
    /// keys moved, until the pointer scrolls it somewhere else.
    reveal: bool,
    /// The scrollbar whose thumb the pointer is over.
    pointed_bar: Option<Axis>,
}

impl Picker {
    /// A closed picker of `kind`, its weeks beginning on the person's first
    /// day of the week.
    #[must_use]
    pub fn new(kind: Kind) -> Self {
        let start = Value {
            date: Date::new(1970, 1, 1).unwrap_or(Date::FIRST),
            time: Time::MIDNIGHT,
        };
        Self {
            kind,
            first: None,
            words: None,
            style: PickerStyle::standard(),
            open: false,
            value: start,
            opened: start,
            opened_text: None,
            shown: start.date,
            focus: start.date,
            today: start.date,
            part: Part::Days,
            typed: None,
            hovered: None,
            held: None,
            scroll: Cell::new(Scroll::default()),
            reveal: true,
            pointed_bar: None,
        }
    }

    /// Overrides the week's first day, e.g. for a settings window where the user changes that
    /// preference live.
    #[must_use]
    pub fn with_first_weekday(mut self, first: Weekday) -> Self {
        self.first = Some(first);
        self
    }

    #[must_use]
    pub fn with_words(mut self, words: Words) -> Self {
        self.words = Some(words);
        self
    }

    #[must_use]
    pub fn with_style(mut self, style: PickerStyle) -> Self {
        self.style = style;
        self
    }

    #[must_use]
    pub const fn style(&self) -> &PickerStyle {
        &self.style
    }

    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    #[must_use]
    pub fn first_weekday(&self) -> Weekday {
        self.first.unwrap_or_else(first_weekday)
    }

    #[must_use]
    pub fn words(&self) -> Cow<'_, Words> {
        self.words.as_ref().map_or_else(
            || Cow::Owned(Words::for_preferences(&crate::regional::preferences())),
            Cow::Borrowed,
        )
    }

    #[must_use]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    #[must_use]
    pub const fn value(&self) -> Value {
        self.value
    }

    /// The first day of the month the calendar shows.
    #[must_use]
    pub const fn shown(&self) -> Date {
        self.shown
    }

    /// The day the calendar's keys are on.
    #[must_use]
    pub const fn focus(&self) -> Date {
        self.focus
    }

    #[must_use]
    pub const fn today(&self) -> Date {
        self.today
    }

    #[must_use]
    pub const fn part(&self) -> Part {
        self.part
    }

    #[must_use]
    pub const fn hovered(&self) -> Option<Target> {
        self.hovered
    }

    #[must_use]
    pub const fn held(&self) -> Option<Target> {
        self.held
    }

    /// Open at `value`, ringing `today`, with the keys on the calendar's
    /// chosen day, or on the clock's hours when it has no calendar.
    pub fn open(&mut self, value: Value, today: Date) {
        let value = Value {
            date: value.date,
            time: self.kind.hold(value.time),
        };
        self.open = true;
        self.value = value;
        self.opened = value;
        self.opened_text = None;
        self.shown = value.date.first_of_month();
        self.focus = value.date;
        self.today = today;
        self.part = if self.kind.has_date() {
            Part::Days
        } else {
            Part::Unit(Unit::Hours)
        };
        self.typed = None;
        self.hovered = None;
        self.held = None;
        self.scroll.set(Scroll::default());
        self.reveal = true;
        self.pointed_bar = None;
    }

    /// Open at what `field` says, read as `writing` reads it, or at `now`
    /// when it says nothing that can be read: an empty field, or one being
    /// typed into. What the field said is kept, for Escape to put back.
    pub fn open_from(&mut self, field: &Field, writing: &dyn Writing, now: Value) {
        self.open(writing.read(field.text(), now).unwrap_or(now), now.date);
        self.opened_text = Some(field.text().to_owned());
    }

    /// Put it away, keeping its value. Answers whether it was open.
    pub fn close(&mut self) -> bool {
        self.held = None;
        self.hovered = None;
        self.typed = None;
        self.pointed_bar = None;
        let scroll = self.scroll.get_mut();
        scroll.across.release();
        scroll.down.release();
        std::mem::take(&mut self.open)
    }

    /// Applies response to field (returning whether text changed), restoring pre-open text on
    /// Escape.
    /// Types over the field's text instead of replacing it directly so the field's undo history can
    /// revert picks.
    pub fn apply(&self, response: Response, field: &mut Field, writing: &dyn Writing) -> bool {
        let text = match response {
            Response::Changed | Response::Chosen => writing.write(self.value),
            Response::Cancelled => match &self.opened_text {
                Some(text) => text.clone(),
                None => return false,
            },
            _ => return false,
        };
        if field.text() == text {
            return false;
        }
        field.select_all();
        if text.is_empty() {
            field.edit(seeddesk_ui::TextFieldEdit::Delete {
                direction: seeddesk_ui::TextDirection::Backward,
                word: false,
            });
        } else {
            field.insert(&text);
        }
        true
    }

    /// Lays out the picker below anchor within window, preserving scroll offset or scrolling
    /// minimally to reveal the focused part after key navigation.
    #[must_use]
    pub fn layout(&self, anchor: Rect, window: Rect) -> Layout {
        let start = layout::layout(
            self.kind,
            self.shown,
            self.first_weekday(),
            anchor,
            window,
            &self.style.popover,
        );
        let mut scroll = self.scroll.get();
        scroll.across.clamp(start.across);
        scroll.down.clamp(start.down);
        if self.reveal && start.scrolls() {
            if let Some(area) = self.keys_area(&start) {
                let origin = start.placed.content;
                let span = |from: i32, to: i32, length: i32| {
                    (
                        usize::try_from(from - to).unwrap_or(0),
                        usize::try_from(length).unwrap_or(0),
                    )
                };
                let (from, length) = span(area.x, origin.x, area.width);
                scroll.across.reveal(from, length, start.across);
                let (from, length) = span(area.y, origin.y, area.height);
                scroll.down.reveal(from, length, start.down);
            }
        }
        self.scroll.set(scroll);
        start.scrolled(scroll.across, scroll.down)
    }

    /// Where the part with the keys stands: the day they are on, **Today**,
    /// or one part of the clock with the buttons above and below it.
    fn keys_area(&self, layout: &Layout) -> Option<Rect> {
        match self.part {
            Part::Days => layout.cell_of(self.focus),
            Part::Today => layout.area(Target::Today),
            Part::Unit(unit) => layout
                .segment(unit)
                .map(|segment| segment.up.union(segment.down)),
        }
    }

    /// How far it is scrolled across and down, in pixels.
    #[must_use]
    pub fn scrolled(&self) -> (usize, usize) {
        let scroll = self.scroll.get();
        (scroll.across.offset(), scroll.down.offset())
    }

    /// Handles a key while open: unhandled keys return Response::Kept (never leaked to the
    /// underlying field), and navigation schedules reveal-into-view on next layout.
    pub fn key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> Response {
        let response = self.keyed(key, modifiers, typed);
        if response.redraw() {
            self.reveal = true;
        }
        response
    }

    fn keyed(&mut self, key: Key, modifiers: TextFieldModifiers, typed: Option<&str>) -> Response {
        if !self.open {
            return Response::Ignored;
        }
        let space = key == Key::Character && typed == Some(" ");
        match key {
            Key::Escape => {
                self.value = self.opened;
                self.close();
                return Response::Cancelled;
            }
            Key::Enter => {
                if self.part == Part::Days {
                    self.value.date = self.focus;
                }
                self.close();
                return Response::Chosen;
            }
            Key::Tab => return self.step_part(!modifiers.shift),
            _ => {}
        }
        match self.part {
            Part::Days => self.calendar_key(key, modifiers.shift, space),
            Part::Today if space => self.act(Target::Today),
            Part::Today => Response::Kept,
            Part::Unit(unit) => self.clock_key(unit, key, typed),
        }
    }

    fn calendar_key(&mut self, key: Key, shift: bool, space: bool) -> Response {
        if space {
            return self.act(Target::Day(self.focus));
        }
        let focus = self.focus;
        let moved = match key {
            Key::Left => focus.add_days(-1),
            Key::Right => focus.add_days(1),
            Key::Up => focus.add_days(-7),
            Key::Down => focus.add_days(7),
            Key::PageUp if shift => focus.add_years(-1),
            Key::PageDown if shift => focus.add_years(1),
            Key::PageUp => focus.add_months(-1),
            Key::PageDown => focus.add_months(1),
            Key::Home => focus.add_days(-self.column(focus)),
            Key::End => focus.add_days(6 - self.column(focus)),
            _ => return Response::Kept,
        };
        self.focus_on(moved)
    }

    fn column(&self, day: Date) -> i64 {
        i64::try_from((day.weekday().index() + 7 - self.first_weekday().index()) % 7).unwrap_or(0)
    }

    /// Put the calendar's keys on one day, turning to its month.
    fn focus_on(&mut self, day: Date) -> Response {
        if day == self.focus {
            return Response::Kept;
        }
        self.focus = day;
        self.shown = day.first_of_month();
        Response::Moved
    }

    fn clock_key(&mut self, unit: Unit, key: Key, typed: Option<&str>) -> Response {
        match key {
            Key::Up => self.step(unit, 1),
            Key::Down => self.step(unit, -1),
            Key::PageUp => self.step(unit, 10),
            Key::PageDown => self.step(unit, -10),
            Key::Home => self.set(unit, 0),
            Key::End => self.set(unit, unit.last(self.kind)),
            Key::Left | Key::Right => {
                let all = units(self.kind);
                let at = all.iter().position(|each| *each == unit).unwrap_or(0);
                let next = if key == Key::Right {
                    all.get(at + 1)
                } else {
                    at.checked_sub(1).and_then(|at| all.get(at))
                };
                match next {
                    Some(next) => self.part_to(Part::Unit(*next)),
                    None => Response::Kept,
                }
            }
            Key::Character => match typed.and_then(|typed| typed.parse::<u32>().ok()) {
                Some(digit) if typed.is_some_and(|typed| typed.len() == 1) => {
                    self.type_digit(unit, digit)
                }
                _ => Response::Kept,
            },
            _ => Response::Kept,
        }
    }

    /// A digit typed into one part of the clock: the first of two, or the
    /// second, which moves the keys on to the next part.
    fn type_digit(&mut self, unit: Unit, digit: u32) -> Response {
        let last = unit.last(self.kind);
        let (value, more) = match self.typed.take() {
            Some(first) if first * 10 + digit <= last => (first * 10 + digit, false),
            _ => (digit.min(last), digit * 10 <= last),
        };
        // Digits on a twelve-hour clock retain the period already shown.
        // Values above twelve still accept an explicitly typed 24-hour hour.
        let hour = if unit == Unit::Hours && self.twelve_hour() && value <= 12 {
            value % 12 + (self.get(unit) / 12) * 12
        } else {
            value
        };
        let changed = self.set(unit, hour);
        if more {
            self.typed = Some(value);
            return changed;
        }
        let all = units(self.kind);
        if let Some(next) = all
            .iter()
            .position(|each| *each == unit)
            .and_then(|at| all.get(at + 1))
        {
            self.part = Part::Unit(*next);
        }
        if changed == Response::Kept {
            Response::Moved
        } else {
            changed
        }
    }

    /// Count one part of the clock up or down by `by`: round, for a time of
    /// day and for the minutes and seconds of a length, and stopping at its
    /// ends for a length's hours.
    fn step(&mut self, unit: Unit, by: i64) -> Response {
        self.typed = None;
        let last = i64::from(unit.last(self.kind));
        let now = i64::from(self.get(unit));
        let next = if self.kind.wraps() || unit != Unit::Hours {
            (now + by).rem_euclid(last + 1)
        } else {
            (now + by).clamp(0, last)
        };
        self.set(unit, u32::try_from(next).unwrap_or(0))
    }

    fn get(&self, unit: Unit) -> u32 {
        let time = self.value.time;
        match unit {
            Unit::Hours => time.hours(),
            Unit::Minutes => time.minutes(),
            Unit::Seconds => time.seconds(),
        }
    }

    fn twelve_hour(&self) -> bool {
        self.kind.wraps() && crate::regional::preferences().uses_twelve_hour_clock()
    }

    /// The displayed value; countdown lengths retain their elapsed-time form.
    fn unit_text(&self, unit: Unit) -> String {
        if unit == Unit::Hours && self.kind.wraps() {
            let mut civil = calendar_civil(self.value.date);
            civil.hour = self.value.time.hours() as u8;
            crate::regional::preferences().display_hour(civil)
        } else {
            format!("{:02}", self.get(unit))
        }
    }

    fn set(&mut self, unit: Unit, value: u32) -> Response {
        let time = self.value.time;
        let (hours, minutes, seconds) = match unit {
            Unit::Hours => (value, time.minutes(), time.seconds()),
            Unit::Minutes => (time.hours(), value.min(59), time.seconds()),
            Unit::Seconds => (time.hours(), time.minutes(), value.min(59)),
        };
        let next = self
            .kind
            .hold(Time::new(hours, minutes, seconds).unwrap_or(time));
        if next == time {
            return Response::Kept;
        }
        self.value.time = next;
        Response::Changed
    }

    fn step_part(&mut self, forward: bool) -> Response {
        let mut parts = Vec::new();
        if self.kind.has_date() {
            parts.extend([Part::Days, Part::Today]);
        }
        parts.extend(units(self.kind).iter().map(|unit| Part::Unit(*unit)));
        let at = parts
            .iter()
            .position(|part| *part == self.part)
            .unwrap_or(0);
        let count = parts.len();
        let next = if forward {
            (at + 1) % count
        } else {
            (at + count - 1) % count
        };
        self.part_to(parts[next])
    }

    fn part_to(&mut self, part: Part) -> Response {
        self.typed = None;
        if self.part == part {
            return Response::Kept;
        }
        self.part = part;
        Response::Moved
    }

    /// What a press of the primary button at one point does to the open
    /// picker laid out at `layout`. A press off it puts it away and does
    /// nothing more. A press on a scrollbar takes hold of it.
    pub fn press(&mut self, layout: &Layout, x: f64, y: f64) -> Response {
        if !self.open {
            return Response::Ignored;
        }
        match popover::press(&layout.placed, x, y) {
            Press::On => {
                let scroll = self.scroll.get_mut();
                if scroll.down.press(layout.vertical, x, y, layout.down)
                    || scroll.across.press(layout.horizontal, x, y, layout.across)
                {
                    self.reveal = false;
                    self.hovered = None;
                    return Response::Moved;
                }
                match layout.target_at(x, y) {
                    Some(target) if self.enabled(target) => {
                        // What the pointer pressed is where the person is
                        // looking: the view stays where it is.
                        self.reveal = false;
                        self.held = Some(target);
                        self.act(target)
                    }
                    _ => Response::Kept,
                }
            }
            Press::Away | Press::Lands => {
                self.close();
                Response::Closed
            }
        }
    }

    /// The primary button going up. Answers whether a target or a
    /// scrollbar was held.
    pub fn release(&mut self) -> bool {
        let scroll = self.scroll.get_mut();
        let bar = scroll.across.release() | scroll.down.release();
        self.held.take().is_some() | bar
    }

    /// The pointer moving to one point, or leaving the window for `None`.
    /// A scrollbar it holds follows it. Answers whether what it is over, or
    /// where the picker is scrolled, changed.
    pub fn hover(&mut self, layout: &Layout, at: Option<(f64, f64)>) -> bool {
        let scroll = self.scroll.get_mut();
        let dragging = scroll.across.held() || scroll.down.held();
        let mut moved = false;
        if let Some((x, y)) = at {
            moved |= scroll.across.drag(layout.horizontal, x, y, layout.across);
            moved |= scroll.down.drag(layout.vertical, x, y, layout.down);
        }
        let bar = at.and_then(|(x, y)| {
            [layout.horizontal, layout.vertical]
                .into_iter()
                .find(|bar| bar.is_shown() && bar.thumb.holds(x, y))
                .map(Scrollbar::axis)
        });
        let over = at
            .filter(|_| !dragging)
            .and_then(|(x, y)| layout.target_at(x, y));
        let over = over.filter(|target| self.enabled(*target));
        let lit = std::mem::replace(&mut self.pointed_bar, bar) != bar;
        let hovered = std::mem::replace(&mut self.hovered, over) != over;
        moved | lit | hovered
    }

    /// Wheel input (notches > 0 scrolls down): steps calendar forward or clock unit down (so
    /// wheel-up increments).
    /// When the picker overflows its window, wheel scrolls the viewport instead (vertical first,
    /// horizontal only if vertical fits).
    pub fn wheel(&mut self, layout: &Layout, x: f64, y: f64, notches: i32) -> Response {
        if !self.open || notches == 0 {
            return Response::Ignored;
        }
        if !layout.placed.holds(x, y) {
            return Response::Ignored;
        }
        if layout.scrolls() {
            self.reveal = false;
            let step = layout::wheel_step(self.kind);
            let scroll = self.scroll.get_mut();
            let (view, extent) = if layout.down.scrolls() {
                (&mut scroll.down, layout.down)
            } else {
                (&mut scroll.across, layout.across)
            };
            return if view.wheel(Wheel::notches(notches), step, 1.0, extent) {
                Response::Moved
            } else {
                Response::Kept
            };
        }
        if layout.calendar.holds(x, y) {
            return self.focus_on(self.focus.add_months(i64::from(notches)));
        }
        for segment in &layout.segments {
            let column = Rect::new(
                segment.value.x,
                segment.up.y,
                segment.value.width,
                segment.down.bottom() - segment.up.y,
            );
            if column.holds(x, y) {
                self.part = Part::Unit(segment.unit);
                return self.step(segment.unit, -i64::from(notches));
            }
        }
        Response::Kept
    }

    /// Whether one target can be used now: the calendar does not turn past
    /// the first or the last month it offers.
    #[must_use]
    pub fn enabled(&self, target: Target) -> bool {
        match target {
            Target::Previous => self.shown > Date::FIRST,
            Target::Next => self.shown < Date::LAST.first_of_month(),
            _ => true,
        }
    }

    fn act(&mut self, target: Target) -> Response {
        self.typed = None;
        match target {
            Target::Previous | Target::Next => {
                let by = if target == Target::Next { 1 } else { -1 };
                self.part = Part::Days;
                let focus = self.focus.add_months(by);
                if self.focus_on(focus) == Response::Kept {
                    return Response::Kept;
                }
                Response::Moved
            }
            Target::Day(day) => self.choose_day(day, Part::Days),
            Target::Today => self.choose_day(self.today, Part::Today),
            Target::Unit(unit) => self.part_to(Part::Unit(unit)),
            Target::Up(unit) => {
                self.part = Part::Unit(unit);
                self.step(unit, 1)
            }
            Target::Down(unit) => {
                self.part = Part::Unit(unit);
                self.step(unit, -1)
            }
        }
    }

    /// Choose one day: a picker of a day alone goes away with it, and one of
    /// a day and a time stays open for the time.
    fn choose_day(&mut self, day: Date, part: Part) -> Response {
        self.part = part;
        self.focus_on(day);
        self.value.date = day;
        if self.kind == Kind::Date {
            self.close();
            return Response::Chosen;
        }
        Response::Changed
    }
}

#[cfg(test)]
mod tests {
    use super::{
        Date, Kind, Part, Picker, Response as R, Target as T, Time, Unit as U, Value, Weekday,
        Writing,
    };
    use crate::field::Field;
    use crate::geom::Rect;
    use crate::keys::Key as K;
    use crate::test_harness::{MOD_PLAIN as PLAIN, MOD_SHIFT as SHIFT};

    const WINDOW: Rect = Rect::new(0, 0, 900, 700);
    const FIELD: Rect = Rect::new(40, 40, 260, 30);
    const SETTINGS: Rect = Rect::new(0, 0, 850, 622);
    const SCROLLED: Rect = Rect::new(40, 290, 300, 30);

    fn day(y: i64, m: u32, d: u32) -> Date {
        Date::new(y, m, d).unwrap()
    }
    fn d26(m: u32, d: u32) -> Date {
        day(2026, m, d)
    }
    fn at(date: Date, h: u32, m: u32) -> Value {
        Value {
            date,
            time: Time::new(h, m, 0).unwrap(),
        }
    }
    fn opened(kind: Kind, value: Value) -> Picker {
        let mut p = Picker::new(kind).with_first_weekday(Weekday::Monday);
        p.open(value, d26(10, 4));
        p
    }
    fn press(p: &mut Picker, target: T) -> R {
        let l = p.layout(FIELD, WINDOW);
        let (x, y) = l.area(target).expect("target shown").middle();
        p.press(&l, x, y)
    }
    fn keys(p: &mut Picker, ks: &[K]) {
        for &k in ks {
            p.key(k, PLAIN, None);
        }
    }
    fn typed(p: &mut Picker, text: &str) -> R {
        text.chars().fold(R::Ignored, |_, ch| {
            p.key(K::Character, PLAIN, Some(&ch.to_string()))
        })
    }
    fn whole(l: &super::Layout, area: Rect) -> bool {
        l.viewport.intersect(area) == area
    }
    fn wheel_to(p: &mut Picker, target: T, anchor: Rect, window: Rect) -> super::Layout {
        let mut l = p.layout(anchor, window);
        let (x, y) = l.viewport.middle();
        while p.wheel(&l, x, y, -1) == R::Moved {
            l = p.layout(anchor, window);
        }
        for _ in 0..200 {
            if whole(&l, l.area(target).expect("target")) {
                return l;
            }
            p.wheel(&l, x, y, 1);
            l = p.layout(anchor, window);
        }
        panic!("{target:?} never came into view");
    }

    struct RestoreAppearance(seeddesk_ui::appearance::Snapshot);
    impl Drop for RestoreAppearance {
        fn drop(&mut self) {
            seeddesk_ui::appearance::adopt(self.0.clone());
        }
    }
    fn largest_text(theme: &str) {
        use seeddesk_ui::appearance::{self, theme::ThemeName, Snapshot, TextSize};
        let mut s = Snapshot::default();
        s.preferences.text_size = TextSize::LARGEST;
        s.preferences.theme = ThemeName::new(theme).expect("shipped theme");
        appearance::adopt(s);
    }

    #[test]
    fn calendar_navigation_selection_dismiss_field_apply_and_custom_writing() {
        let mut p = opened(Kind::Date, at(d26(10, 30), 0, 0));
        assert_eq!(
            (p.part(), p.key(K::Right, PLAIN, None)),
            (Part::Days, R::Moved)
        );
        assert_eq!(p.focus(), d26(10, 31));
        keys(&mut p, &[K::Down]);
        assert_eq!((p.focus(), p.shown()), (d26(11, 7), d26(11, 1)));
        keys(&mut p, &[K::Up, K::Left]);
        assert_eq!((p.focus(), p.value().date), (d26(10, 30), d26(10, 30)));

        let mut p = opened(Kind::Date, at(d26(1, 31), 0, 0));
        for (k, mods, exp) in [
            (K::PageDown, PLAIN, d26(2, 28)),
            (K::PageUp, PLAIN, d26(1, 28)),
            (K::PageUp, SHIFT, day(2025, 1, 28)),
            (K::PageDown, SHIFT, d26(1, 28)),
            (K::PageDown, SHIFT, day(2027, 1, 28)),
        ] {
            p.key(k, mods, None);
            assert_eq!(p.focus(), exp);
        }

        for (first, s, e) in [
            (Weekday::Monday, d26(10, 12), d26(10, 18)),
            (Weekday::Sunday, d26(10, 11), d26(10, 17)),
        ] {
            let mut p = Picker::new(Kind::Date).with_first_weekday(first);
            p.open(at(d26(10, 14), 0, 0), d26(10, 4));
            keys(&mut p, &[K::Home]);
            assert_eq!(p.focus(), s);
            keys(&mut p, &[K::End]);
            assert_eq!(p.focus(), e);
        }

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        keys(&mut p, &[K::Right]);
        assert!(
            p.key(K::Enter, PLAIN, None) == R::Chosen
                && !p.is_open()
                && p.value().date == d26(10, 15)
        );

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        keys(&mut p, &[K::Left]);
        assert!(
            p.key(K::Character, PLAIN, Some(" ")) == R::Chosen && p.value().date == d26(10, 13)
        );

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        assert!(
            press(&mut p, T::Day(d26(10, 20))) == R::Chosen
                && !p.is_open()
                && p.value().date == d26(10, 20)
        );

        let dt_kind = Kind::DateTime { seconds: false };
        let mut dt = opened(dt_kind, at(d26(10, 14), 7, 30));
        assert_eq!(press(&mut dt, T::Day(d26(11, 2))), R::Changed);
        assert!(dt.is_open() && dt.value() == at(d26(11, 2), 7, 30) && dt.shown() == d26(11, 1));
        assert_eq!(
            (press(&mut dt, T::Today), dt.value().date, dt.part()),
            (R::Changed, d26(10, 4), Part::Today)
        );

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        assert_eq!((press(&mut p, T::Next), p.shown()), (R::Moved, d26(11, 1)));
        assert_eq!(
            (press(&mut p, T::Previous), press(&mut p, T::Previous)),
            (R::Moved, R::Moved)
        );
        assert!(p.is_open() && p.shown() == d26(9, 1) && p.value().date == d26(10, 14));
        let mut first = opened(Kind::Date, at(Date::FIRST, 0, 0));
        assert!(
            !first.enabled(T::Previous)
                && press(&mut first, T::Previous) == R::Kept
                && first.shown() == Date::FIRST
        );

        let mut dt = opened(dt_kind, at(d26(10, 14), 7, 30));
        press(&mut dt, T::Up(U::Hours));
        let l = dt.layout(FIELD, WINDOW);
        assert!(
            dt.press(&l, 1.0, 1.0) == R::Closed
                && !dt.is_open()
                && dt.value() == at(d26(10, 14), 8, 30)
        );
        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        let l = p.layout(FIELD, WINDOW);
        let (fx, fy) = FIELD.middle();
        assert_eq!(
            (p.press(&l, fx, fy), p.press(&l, fx, fy)),
            (R::Closed, R::Ignored)
        );

        let mut field = Field::new("2026-10-14 07:30");
        let mut p = Picker::new(dt_kind).with_first_weekday(Weekday::Monday);
        p.open_from(&field, &dt_kind, at(d26(10, 4), 12, 0));
        assert_eq!(p.value(), at(d26(10, 14), 7, 30));
        let r = press(&mut p, T::Day(d26(10, 16)));
        assert!(p.apply(r, &mut field, &dt_kind) && field.text() == "2026-10-16 07:30");
        let r = press(&mut p, T::Down(U::Minutes));
        p.apply(r, &mut field, &dt_kind);
        assert_eq!(field.text(), "2026-10-16 07:29");
        let r = p.key(K::Escape, PLAIN, None);
        assert!(r == R::Cancelled && p.apply(r, &mut field, &dt_kind));
        assert_eq!(
            (field.text(), p.value()),
            ("2026-10-14 07:30", at(d26(10, 14), 7, 30))
        );

        let mut field = Field::new("2026-10-14");
        let mut p = Picker::new(Kind::Date).with_first_weekday(Weekday::Monday);
        p.open_from(&field, &Kind::Date, at(d26(10, 4), 12, 0));
        let r = press(&mut p, T::Day(d26(10, 1)));
        assert_eq!(r, R::Chosen);
        p.apply(r, &mut field, &Kind::Date);
        assert!(field.text() == "2026-10-01" && field.undo() && field.text() == "2026-10-14");

        let dt_sec = Kind::DateTime { seconds: true };
        let mut bad = Field::new("next tues");
        let mut p = Picker::new(dt_sec);
        let now = Value {
            date: d26(10, 4),
            time: Time::new(14, 23, 35).unwrap(),
        };
        p.open_from(&bad, &dt_sec, now);
        assert_eq!(
            (p.value(), p.focus(), bad.text()),
            (now, now.date, "next tues")
        );
        let r = p.key(K::Enter, PLAIN, None);
        p.apply(r, &mut bad, &dt_sec);
        assert_eq!(bad.text(), "2026-10-04 14:23:35");

        struct Minutes;
        impl Writing for Minutes {
            fn read(&self, text: &str, now: Value) -> Option<Value> {
                let m = text.strip_suffix('m')?.parse::<u64>().ok()?;
                Some(Value {
                    time: Time::from_seconds(m * 60),
                    ..now
                })
            }
            fn write(&self, value: Value) -> String {
                format!("{}m", value.time.total_seconds() / 60)
            }
        }
        let mut field = Field::new("25m");
        let mut p = Picker::new(Kind::Length {
            longest: 24 * 3600,
            seconds: false,
        });
        p.open_from(&field, &Minutes, at(d26(10, 4), 12, 0));
        assert_eq!(p.value().time.total_seconds(), 25 * 60);
        let r = p.key(K::Up, PLAIN, None);
        p.apply(r, &mut field, &Minutes);
        assert_eq!(field.text(), "85m");
    }

    #[test]
    fn time_length_digit_typing_tab_wheel_hover_keys_and_regional() {
        use crate::regional::{self, FirstWeekday, HourCycle, Language, Preferences, Region};
        let picker = Picker::new(Kind::Date);
        let explicit = Picker::new(Kind::Date)
            .with_first_weekday(Weekday::Monday)
            .with_words(super::Words::english());
        let de = Preferences {
            region: Some(Region::Germany),
            language: Language::German,
            first_weekday: Some(FirstWeekday::Wednesday),
            ..Preferences::default()
        };
        regional::with_preferences(&de, || {
            assert_eq!(picker.first_weekday(), Weekday::Wednesday);
            assert_eq!(picker.words().month_title(d26(10, 4)), "Oktober 2026");
            assert_eq!(
                picker.words().day_name(d26(10, 4)),
                "Sonntag, 4. Oktober 2026"
            );
            assert_eq!(
                (
                    explicit.first_weekday(),
                    explicit.words().months[9].as_str()
                ),
                (Weekday::Monday, "October")
            );
        });
        let us = Preferences {
            region: Some(Region::UnitedStates),
            ..Preferences::default()
        };
        regional::with_preferences(&us, || {
            assert_eq!(picker.first_weekday(), Weekday::Sunday);
            assert_eq!(
                picker.words().day_name(d26(10, 4)),
                "Sunday, October 4, 2026"
            );
            let mut p = opened(Kind::Time { seconds: false }, at(d26(10, 4), 13, 30));
            assert!(p.unit_text(U::Hours).starts_with('1') && p.unit_text(U::Hours).contains("PM"));
            p.part_to(Part::Unit(U::Hours));
            typed(&mut p, "09");
            assert!(p.value().time.hours() == 21 && p.unit_text(U::Hours).contains("PM"));
            let l = p.layout(FIELD, WINDOW);
            let text = crate::text::Text::new().expect("font");
            assert!(
                l.segment(U::Hours).unwrap().value.width
                    >= text.measure(&p.unit_text(U::Hours), crate::theme::text_size())
            );
            p.set(U::Hours, 23);
            p.step(U::Hours, 1);
            assert!(p.value().time.hours() == 0 && p.unit_text(U::Hours).contains("AM"));

            let len = opened(
                Kind::Length {
                    longest: 86400,
                    seconds: false,
                },
                at(d26(10, 4), 13, 30),
            );
            assert_eq!(
                (
                    len.unit_text(U::Hours).as_str(),
                    len.kind().write(len.value()).as_str()
                ),
                ("13", "13:30")
            );
            regional::with_preferences(
                &Preferences {
                    hour_cycle: Some(HourCycle::TwentyFour),
                    ..us.clone()
                },
                || {
                    assert_eq!(p.unit_text(U::Hours), "00");
                },
            );
        });

        let mut clock = opened(Kind::Time { seconds: false }, at(d26(10, 4), 23, 59));
        assert_eq!(
            (clock.part(), clock.key(K::Up, PLAIN, None)),
            (Part::Unit(U::Hours), R::Changed)
        );
        assert_eq!(clock.value().time, Time::new(0, 59, 0).unwrap());
        keys(&mut clock, &[K::Right, K::Up]);
        assert_eq!(clock.value().time, Time::new(0, 0, 0).unwrap());
        keys(&mut clock, &[K::PageDown]);
        assert_eq!(clock.value().time.minutes(), 50);

        let mut len = opened(
            Kind::Length {
                longest: 24 * 3600,
                seconds: true,
            },
            Value {
                date: d26(10, 4),
                time: Time::from_seconds(90),
            },
        );
        assert_eq!(len.key(K::Down, PLAIN, None), R::Kept);
        keys(&mut len, &[K::End]);
        assert_eq!(len.value().time.total_seconds(), 24 * 3600);
        keys(&mut len, &[K::Right, K::Up]);
        assert_eq!(len.value().time.total_seconds(), 24 * 3600);
        keys(&mut len, &[K::Left, K::Home]);
        assert_eq!(len.value().time, Time::new(0, 0, 0).unwrap());

        let mut clock = opened(Kind::Time { seconds: true }, at(d26(10, 4), 12, 0));
        typed(&mut clock, "07");
        assert_eq!(clock.part(), Part::Unit(U::Minutes));
        typed(&mut clock, "453");
        assert_eq!(
            (clock.value().time, clock.part()),
            (Time::new(7, 45, 3).unwrap(), Part::Unit(U::Seconds))
        );
        let mut clock = opened(Kind::Time { seconds: false }, at(d26(10, 4), 12, 0));
        typed(&mut clock, "9");
        assert_eq!(
            (clock.part(), clock.value().time.hours()),
            (Part::Unit(U::Minutes), 9)
        );
        typed(&mut clock, "x");
        assert_eq!(clock.value().time, Time::new(9, 0, 0).unwrap());

        let mut dt = opened(Kind::DateTime { seconds: false }, at(d26(10, 14), 7, 30));
        let mut seen = vec![dt.part()];
        for _ in 0..4 {
            dt.key(K::Tab, PLAIN, None);
            seen.push(dt.part());
        }
        assert_eq!(
            seen,
            [
                Part::Days,
                Part::Today,
                Part::Unit(U::Hours),
                Part::Unit(U::Minutes),
                Part::Days
            ]
        );
        dt.key(K::Tab, SHIFT, None);
        assert_eq!(dt.part(), Part::Unit(U::Minutes));
        dt.key(K::Tab, SHIFT, None);
        dt.key(K::Tab, SHIFT, None);
        assert_eq!(dt.part(), Part::Today);
        assert!(
            dt.key(K::Character, PLAIN, Some(" ")) == R::Changed && dt.value().date == d26(10, 4)
        );

        let l = dt.layout(FIELD, WINDOW);
        let (gx, gy) = l.grid.middle();
        assert!(dt.wheel(&l, gx, gy, 2) == R::Moved && dt.shown() == d26(12, 1));
        let (hx, hy) = l.segment(U::Hours).unwrap().value.middle();
        assert!(dt.wheel(&l, hx, hy, -1) == R::Changed && dt.value().time.hours() == 8);
        assert_eq!(dt.wheel(&l, 1.0, 1.0, 1), R::Ignored);

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        assert_eq!(
            (
                p.key(K::Character, PLAIN, Some("q")),
                p.key(K::Backspace, PLAIN, None)
            ),
            (R::Kept, R::Kept)
        );
        let l = p.layout(FIELD, WINDOW);
        let pt = l.next.middle();
        assert!(
            p.hover(&l, Some(pt))
                && p.hovered() == Some(T::Next)
                && !p.hover(&l, Some(pt))
                && p.hover(&l, None)
        );
        p.press(&l, pt.0, pt.1);
        assert!(p.held() == Some(T::Next) && p.release() && p.held().is_none());
        p.close();
        assert_eq!(p.key(K::Right, PLAIN, None), R::Ignored);
        assert!(
            !R::Ignored.taken() && R::Kept.taken() && R::Cancelled.closed() && !R::Changed.closed()
        );
    }

    #[test]
    fn picker_unscrolled_and_scrolled_overflow_viewport_clip_and_scrollbar() {
        let _restore = RestoreAppearance(seeddesk_ui::appearance::current());
        seeddesk_ui::appearance::adopt(seeddesk_ui::appearance::Snapshot::default());

        for kind in [
            Kind::Date,
            Kind::DateTime { seconds: true },
            Kind::Time { seconds: false },
        ] {
            let p = opened(kind, at(d26(10, 14), 7, 30));
            let l = p.layout(FIELD, WINDOW);
            assert!(!l.scrolls() && l.viewport == l.placed.panel && l.scrolled == (0, 0));
            assert!(!l.vertical.is_shown() && !l.horizontal.is_shown());
            assert_eq!(
                (l.placed.content.width, l.placed.content.height),
                super::content_size(kind)
            );
            assert_eq!(
                if l.calendar.is_empty() {
                    l.clock.x
                } else {
                    l.calendar.x
                },
                l.placed.content.x
            );
            for t in l.targets() {
                let area = l.area(t).unwrap();
                let (x, y) = area.middle();
                assert!(whole(&l, area) && l.target_at(x, y) == Some(t));
            }
        }

        for theme in seeddesk_ui::appearance::theme::SHIPPED {
            largest_text(theme.name);
            for style in [
                super::PickerStyle::standard(),
                super::PickerStyle::bevelled(),
            ] {
                for kind in [
                    Kind::Date,
                    Kind::DateTime { seconds: true },
                    Kind::DateTime { seconds: false },
                ] {
                    let mut p = Picker::new(kind)
                        .with_first_weekday(Weekday::Monday)
                        .with_style(style);
                    p.open(at(d26(10, 14), 7, 30), d26(10, 4));
                    let l = p.layout(SCROLLED, SETTINGS);
                    let (w, h) = super::content_size(kind);
                    assert!(
                        h + style.popover.padding * 2
                            > SCROLLED.y.max(SETTINGS.bottom() - SCROLLED.bottom()),
                        "{}",
                        theme.name
                    );
                    assert!(
                        l.down.scrolls() && !l.across.scrolls(),
                        "{}: {kind:?}",
                        theme.name
                    );
                    assert_eq!(
                        (l.down.content, l.across.content, l.down.viewport),
                        (h as usize, w as usize, l.viewport.height as usize)
                    );
                    assert!(
                        l.vertical.is_shown()
                            && SETTINGS.intersect(l.placed.panel) == l.placed.panel
                    );
                    for t in l.targets() {
                        let mut reach = p.clone();
                        let shown = wheel_to(&mut reach, t, SCROLLED, SETTINGS);
                        let (x, y) = shown.area(t).unwrap().middle();
                        assert_eq!(shown.target_at(x, y), Some(t), "{kind:?}");
                        if reach.enabled(t) {
                            assert!(
                                reach.press(&shown, x, y).taken()
                                    && (reach.held() == Some(t) || !reach.is_open())
                            );
                        }
                    }
                }
            }
        }

        largest_text("original");

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        let l = p.layout(SCROLLED, SETTINGS);
        let vp = l.viewport;
        let hidden = l
            .targets()
            .into_iter()
            .filter_map(|t| l.area(t))
            .find(|a| a.y < vp.bottom() && a.bottom() > vp.bottom())
            .or_else(|| l.area(T::Today))
            .unwrap();
        let (x, y) = (f64::from(hidden.centre_x()), f64::from(vp.bottom()) + 1.0);
        assert!(l.placed.holds(x, y) && l.target_at(x, y).is_none());
        assert!(p.press(&l, x, y) == R::Kept && p.is_open() && p.held().is_none());
        let shows = vp.intersect(hidden);
        if !shows.is_empty() {
            let (sx, sy) = shows.middle();
            assert!(l.target_at(sx, sy).is_some());
        }
        let (tx, ty) = l.vertical.track.middle();
        assert_eq!(l.target_at(tx, ty), None);

        let mut p = opened(Kind::DateTime { seconds: true }, at(d26(10, 1), 7, 30));
        let l = p.layout(SCROLLED, SETTINGS);
        assert!(l.down.scrolls() && whole(&l, l.cell_of(p.focus()).unwrap()));
        for _ in 0..4 {
            p.key(K::Down, PLAIN, None);
            let l = p.layout(SCROLLED, SETTINGS);
            assert!(whole(&l, l.cell_of(p.focus()).unwrap()));
        }
        let deepest = p.scrolled();
        assert!(deepest.1 > 0);
        p.key(K::Up, PLAIN, None);
        let l = p.layout(SCROLLED, SETTINGS);
        assert!(whole(&l, l.cell_of(p.focus()).unwrap()) && p.scrolled() == deepest);
        p.key(K::Tab, PLAIN, None);
        let l = p.layout(SCROLLED, SETTINGS);
        assert!(p.part() == Part::Today && whole(&l, l.today));
        for unit in [U::Hours, U::Minutes, U::Seconds] {
            p.key(K::Tab, PLAIN, None);
            let l = p.layout(SCROLLED, SETTINGS);
            let seg = l.segment(unit).unwrap();
            assert!(p.part() == Part::Unit(unit) && whole(&l, seg.up.union(seg.down)));
        }
        let l = p.layout(SCROLLED, SETTINGS);
        let (mx, my) = l.viewport.middle();
        while p.wheel(&l, mx, my, -1) == R::Moved {}
        for k in [K::Tab, K::PageDown] {
            p.key(k, PLAIN, None);
            let l = p.layout(SCROLLED, SETTINGS);
            assert!(p.part() == Part::Days && whole(&l, l.cell_of(p.focus()).unwrap()));
        }

        let kind = Kind::Time { seconds: true };
        let (narrow, nfield) = (Rect::new(0, 0, 200, 400), Rect::new(8, 40, 180, 30));
        let mut p = opened(kind, at(d26(10, 1), 7, 30));
        let l = p.layout(nfield, narrow);
        assert!(
            l.across.scrolls()
                && !l.down.scrolls()
                && l.horizontal.is_shown()
                && !l.vertical.is_shown()
        );
        assert_eq!(l.across.content, super::content_size(kind).0 as usize);
        for (k, u) in [
            (K::Right, U::Minutes),
            (K::Right, U::Seconds),
            (K::Left, U::Minutes),
            (K::Left, U::Hours),
        ] {
            p.key(k, PLAIN, None);
            let l = p.layout(nfield, narrow);
            assert!(p.part() == Part::Unit(u) && whole(&l, l.segment(u).unwrap().value));
        }
        let l = p.layout(nfield, narrow);
        let (mx, my) = l.viewport.middle();
        let before = p.value().time;
        assert!(
            p.wheel(&l, mx, my, 1) == R::Moved && p.scrolled().0 > 0 && p.value().time == before
        );
        let secs = wheel_to(&mut p, T::Up(U::Seconds), nfield, narrow);
        let (ux, uy) = secs.area(T::Up(U::Seconds)).unwrap().middle();
        assert!(p.press(&secs, ux, uy) == R::Changed && p.value().time.seconds() == 1);

        let mut p = opened(Kind::Date, at(d26(10, 14), 0, 0));
        let mut l = p.layout(SCROLLED, SETTINGS);
        let (shown, start) = (p.shown(), p.scrolled().1);
        let (wx, wy) = (
            f64::from(l.grid.centre_x()),
            f64::from(l.viewport.centre_y()),
        );
        let mut turned = 0;
        while p.wheel(&l, wx, wy, 1) == R::Moved {
            l = p.layout(SCROLLED, SETTINGS);
            turned += 1;
            assert!(turned < 100);
        }
        assert!(
            p.shown() == shown
                && p.scrolled().1 == l.down.furthest()
                && (p.scrolled().1 > start || start == l.down.furthest())
        );
        assert!(p.wheel(&l, wx, wy, 1) == R::Kept && whole(&l, l.today));
        keys(&mut p, &[K::Left, K::Up, K::Up]);
        let l = p.layout(SCROLLED, SETTINGS);
        assert!(whole(&l, l.cell_of(p.focus()).unwrap()));

        let mut p = opened(Kind::Date, at(d26(10, 1), 0, 0));
        let l = p.layout(SCROLLED, SETTINGS);
        let thumb = l.vertical.thumb;
        assert!(l.vertical.is_shown());
        let (x, y) = thumb.middle();
        assert!(
            p.hover(&l, Some((x, y)))
                && p.press(&l, x, y) == R::Moved
                && p.is_open()
                && p.held().is_none()
        );
        let travel = l.vertical.track.bottom() - thumb.bottom();
        assert!(p.hover(&l, Some((x, y + f64::from(travel)))));
        let l = p.layout(SCROLLED, SETTINGS);
        assert!(
            p.scrolled().1 == l.down.furthest()
                && whole(&l, l.today)
                && p.hovered().is_none()
                && p.release()
        );
        p.hover(&l, Some((x, y)));
        assert_eq!(p.scrolled().1, l.down.furthest());
        let track = l.vertical.track;
        assert_eq!(
            p.press(&l, f64::from(track.centre_x()), f64::from(track.y) + 1.0),
            R::Moved
        );
        p.release();
        assert_eq!(p.scrolled().1, 0);
        assert!(p.key(K::Escape, PLAIN, None) == R::Cancelled && p.value().date == d26(10, 1));
    }
}
