//! Single shared layout read by the painter, pointer hit-testing, and Point at...; always lays out
//! six weeks so panel height stays constant across months, shifting all boxes via
//! `Layout::scrolled` inside a viewport when the window is too small.

use seeddesk_ui::appearance::metric;

use super::value::{Date, Kind, Weekday};
use crate::geom::Rect;
use crate::popover::{self, Placed, PopoverStyle, Spec};
use crate::scroll_view::{Extent, ScrollView};
use crate::scrollbar::Scrollbar;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Unit {
    Hours,
    Minutes,
    Seconds,
}

impl Unit {
    #[must_use]
    pub const fn last(self, kind: Kind) -> u32 {
        match self {
            Self::Hours => kind.last_hour(),
            Self::Minutes | Self::Seconds => 59,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Target {
    Previous,
    Next,
    Day(Date),
    Today,
    Unit(Unit),
    Up(Unit),
    Down(Unit),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Segment {
    pub unit: Unit,
    pub value: Rect,
    pub up: Rect,
    pub down: Rect,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Layout {
    pub placed: Placed,
    pub calendar: Rect,
    pub previous: Rect,
    pub title: Rect,
    pub next: Rect,
    pub weekdays: Vec<(Weekday, Rect)>,
    pub grid: Rect,
    pub cells: Vec<Rect>,
    pub first: Option<Date>,
    pub today: Rect,
    pub divider: Rect,
    pub clock: Rect,
    pub segments: Vec<Segment>,
    pub colons: Vec<Rect>,
    pub viewport: Rect,
    pub across: Extent,
    pub down: Extent,
    pub scrolled: (i32, i32),
    pub horizontal: Scrollbar,
    pub vertical: Scrollbar,
}

#[derive(Clone, Copy, Debug)]
struct Metrics {
    cell: i32,
    weekday: i32,
    button: i32,
    gap: i32,
    segment_width: i32,
    segment_height: i32,
    step: i32,
    colon: i32,
}

fn metrics(kind: Kind) -> Metrics {
    Metrics {
        cell: metric(32),
        weekday: metric(22),
        button: metric(30),
        gap: metric(8),
        segment_width: metric(
            if kind.wraps() && crate::regional::preferences().uses_twelve_hour_clock() {
                80
            } else {
                46
            },
        ),
        segment_height: metric(34),
        step: metric(22),
        colon: metric(12),
    }
}

/// How far one notch of the wheel scrolls a picker too big for its window:
/// a week of the calendar.
#[must_use]
pub(super) fn wheel_step(kind: Kind) -> usize {
    usize::try_from(metrics(kind).cell).unwrap_or(1).max(1)
}

#[must_use]
pub fn units(kind: Kind) -> &'static [Unit] {
    match kind {
        Kind::Date => &[],
        _ if kind.seconds() => &[Unit::Hours, Unit::Minutes, Unit::Seconds],
        _ => &[Unit::Hours, Unit::Minutes],
    }
}

fn parts(kind: Kind, metrics: Metrics) -> ((i32, i32), (i32, i32)) {
    let calendar = if kind.has_date() {
        (
            metrics.cell * 7,
            metrics.cell * 7 + metrics.weekday + metrics.gap + metrics.button,
        )
    } else {
        (0, 0)
    };
    let count = i32::try_from(units(kind).len()).unwrap_or(0);
    let clock = if count > 0 {
        (
            count * metrics.segment_width + (count - 1) * metrics.colon,
            metrics.step * 2 + metrics.segment_height,
        )
    } else {
        (0, 0)
    };
    (calendar, clock)
}

#[must_use]
pub fn content_size(kind: Kind) -> (i32, i32) {
    let metrics = metrics(kind);
    let ((calendar_width, calendar_height), (clock_width, clock_height)) = parts(kind, metrics);
    let between = if calendar_width > 0 && clock_width > 0 {
        metrics.gap * 2 + 1
    } else {
        0
    };
    (
        calendar_width + between + clock_width,
        calendar_height.max(clock_height),
    )
}

#[must_use]
pub fn spec(kind: Kind, anchor: Rect, style: &PopoverStyle) -> Spec {
    let padding = style.padding;
    let (width, height) = content_size(kind);
    Spec::below(anchor, width + padding * 2, height + padding * 2)
}

#[must_use]
pub fn first_cell(shown: Date, first: Weekday) -> Date {
    let start = shown.first_of_month();
    let lead = (start.weekday().index() + 7 - first.index()) % 7;
    start.add_days(-i64::try_from(lead).unwrap_or(0))
}

#[must_use]
pub fn layout(
    kind: Kind,
    shown: Date,
    first: Weekday,
    anchor: Rect,
    window: Rect,
    style: &PopoverStyle,
) -> Layout {
    let asked = spec(kind, anchor, style);
    let mut placed = popover::place(&asked, window, style);
    // A vertical scrollbar needs extra panel width, and a horizontal one needs extra height.
    let wider = placed.panel.height < asked.height;
    let taller = placed.panel.width < asked.width;
    if wider || taller {
        let bar = scrollbar_thickness();
        let roomier = Spec {
            width: asked.width + if wider { bar } else { 0 },
            height: asked.height + if taller { bar } else { 0 },
            ..asked
        };
        placed = popover::place(&roomier, window, style);
    }
    lay_out(kind, shown, first, placed)
}

/// How thick a picker's scrollbars are: as thick as a menu's.
fn scrollbar_thickness() -> i32 {
    metric(12)
}

#[must_use]
pub fn lay_out(kind: Kind, shown: Date, first: Weekday, placed: Placed) -> Layout {
    let metrics = metrics(kind);
    let content = placed.content;
    let ((calendar_width, calendar_height), (clock_width, clock_height)) = parts(kind, metrics);
    let mut layout = Layout {
        placed,
        ..Layout::default()
    };
    let mut left = content.x;
    if calendar_width > 0 {
        let calendar = Rect::new(left, content.y, calendar_width, calendar_height);
        let cell = metrics.cell;
        layout.calendar = calendar;
        layout.previous = Rect::new(calendar.x, calendar.y, cell, cell);
        layout.next = Rect::new(calendar.right() - cell, calendar.y, cell, cell);
        layout.title = Rect::new(
            layout.previous.right(),
            calendar.y,
            calendar.width - cell * 2,
            cell,
        );
        let names = calendar.y + cell;
        layout.weekdays = (0..7)
            .map(|column| {
                (
                    first.after(column),
                    Rect::new(
                        calendar.x + i32::try_from(column).unwrap_or(0) * cell,
                        names,
                        cell,
                        metrics.weekday,
                    ),
                )
            })
            .collect();
        layout.grid = Rect::new(calendar.x, names + metrics.weekday, cell * 7, cell * 6);
        layout.cells = (0..42)
            .map(|index| {
                Rect::new(
                    layout.grid.x + (index % 7) * cell,
                    layout.grid.y + (index / 7) * cell,
                    cell,
                    cell,
                )
            })
            .collect();
        layout.first = Some(first_cell(shown, first));
        layout.today = Rect::new(
            calendar.x,
            layout.grid.bottom() + metrics.gap,
            calendar.width,
            metrics.button,
        );
        left = calendar.right();
        if clock_width > 0 {
            layout.divider = Rect::new(left + metrics.gap, content.y, 1, calendar_height);
            left = layout.divider.right() + metrics.gap;
        }
    }
    if clock_width > 0 {
        let height = calendar_height.max(clock_height);
        let clock = Rect::new(
            left,
            content.y + (height - clock_height) / 2,
            clock_width,
            clock_height,
        );
        layout.clock = clock;
        let mut x = clock.x;
        for (index, unit) in units(kind).iter().enumerate() {
            if index > 0 {
                layout.colons.push(Rect::new(
                    x,
                    clock.y + metrics.step,
                    metrics.colon,
                    metrics.segment_height,
                ));
                x += metrics.colon;
            }
            let value = Rect::new(
                x,
                clock.y + metrics.step,
                metrics.segment_width,
                metrics.segment_height,
            );
            layout.segments.push(Segment {
                unit: *unit,
                up: Rect::new(x, clock.y, metrics.segment_width, metrics.step),
                value,
                down: Rect::new(x, value.bottom(), metrics.segment_width, metrics.step),
            });
            x += metrics.segment_width;
        }
    }
    layout.fit(content_size(kind));
    layout
}

impl Layout {
    /// Fit `width`x`height` into the popover viewport, subtracting scrollbar thickness along each
    /// overflowing axis; adding one scrollbar reduces the perpendicular space and can force the
    /// other axis to overflow too.
    fn fit(&mut self, (width, height): (i32, i32)) {
        let content = self.placed.content;
        let bar = scrollbar_thickness();
        let (mut across, mut down) = (false, false);
        for _ in 0..2 {
            across = width > content.width - if down { bar } else { 0 };
            down = height > content.height - if across { bar } else { 0 };
        }
        if !across && !down {
            self.viewport = self.placed.panel;
            self.across = Extent::pixels(width, width);
            self.down = Extent::pixels(height, height);
            return;
        }
        let shown_width = (content.width - if down { bar } else { 0 }).max(0);
        let shown_height = (content.height - if across { bar } else { 0 }).max(0);
        self.viewport = Rect::new(content.x, content.y, shown_width, shown_height);
        self.across = Extent::pixels(width, shown_width);
        self.down = Extent::pixels(height, shown_height);
        if down {
            self.vertical = Scrollbar::vertical(
                Rect::new(self.viewport.right(), content.y, bar, shown_height),
                0,
                0,
                0,
            );
        }
        if across {
            self.horizontal = Scrollbar::horizontal(
                Rect::new(content.x, self.viewport.bottom(), shown_width, bar),
                0,
                0,
                0,
            );
        }
    }

    #[must_use]
    pub const fn scrolls(&self) -> bool {
        self.across.scrolls() || self.down.scrolls()
    }

    #[must_use]
    pub(super) fn scrolled(mut self, across: ScrollView, down: ScrollView) -> Self {
        let x = i32::try_from(across.within(self.across)).unwrap_or(0);
        let y = i32::try_from(down.within(self.down)).unwrap_or(0);
        self.horizontal = across.bar_across(self.horizontal.track, self.across);
        self.vertical = down.bar(self.vertical.track, self.down);
        self.translate(-x, -y);
        self.scrolled = (x, y);
        self
    }

    fn translate(&mut self, dx: i32, dy: i32) {
        if (dx, dy) == (0, 0) {
            return;
        }
        let shift = |rect: &mut Rect| {
            if !rect.is_empty() {
                *rect = rect.offset(dx, dy);
            }
        };
        for rect in [
            &mut self.calendar,
            &mut self.previous,
            &mut self.title,
            &mut self.next,
            &mut self.grid,
            &mut self.today,
            &mut self.divider,
            &mut self.clock,
        ] {
            shift(rect);
        }
        self.weekdays.iter_mut().for_each(|(_, rect)| shift(rect));
        self.cells.iter_mut().for_each(shift);
        self.colons.iter_mut().for_each(shift);
        for segment in &mut self.segments {
            shift(&mut segment.up);
            shift(&mut segment.value);
            shift(&mut segment.down);
        }
    }

    #[must_use]
    pub fn day(&self, index: usize) -> Option<Date> {
        let first = self.first?;
        (index < self.cells.len()).then(|| first.add_days(i64::try_from(index).unwrap_or(0)))
    }

    #[must_use]
    pub fn cell_of(&self, day: Date) -> Option<Rect> {
        let index = usize::try_from(self.first?.days_until(day)).ok()?;
        self.cells.get(index).copied()
    }

    #[must_use]
    pub fn segment(&self, unit: Unit) -> Option<&Segment> {
        self.segments.iter().find(|segment| segment.unit == unit)
    }

    #[must_use]
    pub fn target_at(&self, x: f64, y: f64) -> Option<Target> {
        if !self.placed.holds(x, y) || !self.viewport.holds(x, y) {
            return None;
        }
        let visible = |rect: Rect| rect.holds(x, y);
        if visible(self.previous) {
            return Some(Target::Previous);
        }
        if visible(self.next) {
            return Some(Target::Next);
        }
        if visible(self.today) {
            return Some(Target::Today);
        }
        if let Some(index) = self.cells.iter().position(|cell| visible(*cell)) {
            return self.day(index).map(Target::Day);
        }
        self.segments.iter().find_map(|segment| {
            if visible(segment.up) {
                Some(Target::Up(segment.unit))
            } else if visible(segment.down) {
                Some(Target::Down(segment.unit))
            } else if visible(segment.value) {
                Some(Target::Unit(segment.unit))
            } else {
                None
            }
        })
    }

    #[must_use]
    pub fn area(&self, target: Target) -> Option<Rect> {
        let area = match target {
            Target::Previous => self.previous,
            Target::Next => self.next,
            Target::Today => self.today,
            Target::Day(day) => self.cell_of(day)?,
            Target::Unit(unit) => self.segment(unit)?.value,
            Target::Up(unit) => self.segment(unit)?.up,
            Target::Down(unit) => self.segment(unit)?.down,
        };
        (!area.is_empty()).then_some(area)
    }

    /// Every target there is, in the order the keyboard reads them.
    #[must_use]
    pub fn targets(&self) -> Vec<Target> {
        let mut targets = Vec::new();
        if !self.calendar.is_empty() {
            targets.push(Target::Previous);
            targets.push(Target::Next);
            targets
                .extend((0..self.cells.len()).filter_map(|index| self.day(index).map(Target::Day)));
            targets.push(Target::Today);
        }
        for segment in &self.segments {
            targets.extend([
                Target::Up(segment.unit),
                Target::Unit(segment.unit),
                Target::Down(segment.unit),
            ]);
        }
        targets
    }
}

#[cfg(test)]
mod tests {
    use super::{content_size, first_cell, units, Layout, Target, Unit};
    use crate::date_picker::value::{Date, Kind, Weekday};
    use crate::geom::Rect;
    use crate::popover::PopoverStyle;

    fn layout(kind: Kind, shown: Date, first: Weekday, anchor: Rect, window: Rect) -> Layout {
        super::layout(
            kind,
            shown,
            first,
            anchor,
            window,
            &PopoverStyle::standard(),
        )
    }

    const WINDOW: Rect = Rect::new(0, 0, 900, 700);
    const FIELD: Rect = Rect::new(40, 40, 240, 30);

    fn day(year: i64, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    #[test]
    fn the_first_column_is_the_persons_first_day_of_the_week() {
        // `2026-10-01` is a Thursday.
        let october = day(2026, 10, 1);
        assert_eq!(first_cell(october, Weekday::Monday), day(2026, 9, 28));
        assert_eq!(first_cell(october, Weekday::Sunday), day(2026, 9, 27));
        assert_eq!(first_cell(october, Weekday::Saturday), day(2026, 9, 26));
        assert_eq!(first_cell(october, Weekday::Thursday), october);
        let sunday_first = layout(Kind::Date, october, Weekday::Sunday, FIELD, WINDOW);
        assert_eq!(sunday_first.weekdays[0].0, Weekday::Sunday);
        assert_eq!(sunday_first.weekdays[6].0, Weekday::Saturday);
        assert_eq!(sunday_first.day(0), Some(day(2026, 9, 27)));
        assert_eq!(sunday_first.day(41), Some(day(2026, 11, 7)));
    }

    #[test]
    fn a_calendar_is_six_weeks_of_days_under_their_names() {
        let open = layout(Kind::Date, day(2026, 2, 1), Weekday::Monday, FIELD, WINDOW);
        assert_eq!(open.cells.len(), 42);
        assert_eq!(open.weekdays.len(), 7);
        for (index, cell) in open.cells.iter().enumerate() {
            assert_eq!(cell.x, open.weekdays[index % 7].1.x, "under its weekday");
            assert!(open.grid.intersect(*cell) == *cell);
        }
        assert!(
            open.placed.panel.y >= FIELD.bottom(),
            "it hangs below its field"
        );
        assert!(open.placed.content.intersect(open.calendar) == open.calendar);
        assert!(open.clock.is_empty() && open.segments.is_empty());
        let middle = open.cells[10];
        assert_eq!(
            open.target_at(f64::from(middle.centre_x()), f64::from(middle.centre_y())),
            Some(Target::Day(day(2026, 2, 5)))
        );
        assert_eq!(open.cell_of(day(2026, 2, 5)), Some(middle));
        assert_eq!(
            open.cell_of(day(2026, 4, 1)),
            None,
            "not one of the six weeks"
        );
    }

    #[test]
    fn a_clock_stands_beside_the_calendar_and_counts_what_it_shows() {
        let kind = Kind::DateTime { seconds: true };
        let open = layout(kind, day(2026, 10, 1), Weekday::Monday, FIELD, WINDOW);
        assert_eq!(units(kind), &[Unit::Hours, Unit::Minutes, Unit::Seconds]);
        assert_eq!(open.segments.len(), 3);
        assert_eq!(open.colons.len(), 2);
        assert!(open.clock.x > open.calendar.right(), "beside it");
        assert!(open.divider.x > open.calendar.right() && open.divider.x < open.clock.x);
        let hours = open.segments[0];
        assert!(hours.up.bottom() <= hours.value.y && hours.value.bottom() <= hours.down.y);
        let (x, y) = (
            f64::from(hours.up.centre_x()),
            f64::from(hours.up.centre_y()),
        );
        assert_eq!(open.target_at(x, y), Some(Target::Up(Unit::Hours)));
        let (width, height) = content_size(kind);
        assert_eq!(open.placed.content.width, width);
        assert!(height >= open.calendar.height && height >= open.clock.height);
        let time = layout(
            Kind::Time { seconds: false },
            day(2026, 10, 1),
            Weekday::Monday,
            FIELD,
            WINDOW,
        );
        assert!(time.calendar.is_empty() && time.cells.is_empty());
        assert_eq!(time.segments.len(), 2);
    }

    #[test]
    fn nothing_off_the_panel_is_a_target() {
        let open = layout(Kind::Date, day(2026, 10, 1), Weekday::Monday, FIELD, WINDOW);
        assert_eq!(open.target_at(1.0, 1.0), None);
        let panel = open.placed.panel;
        assert_eq!(
            open.target_at(f64::from(panel.x + 2), f64::from(panel.y + 2)),
            None,
            "its padding is no target"
        );
        assert!(open
            .targets()
            .iter()
            .all(|target| open.area(*target).is_some()));
    }
}
