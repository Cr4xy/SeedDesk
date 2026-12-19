//! Accessibility (Point at...) hierarchy and probe points for the picker: calendar day grid cells,
//! clock spin buttons, and field trigger button.

use super::layout::{Layout, Target};
use super::paint::{BUTTON_DRAW, DRAW};
use super::value::Kind;
use super::{Picker, Words};
use crate::geom::Rect;
use crate::popover;
use crate::widget::{Hierarchy, WidgetSource};
use crate::widget_source;

pub const PICKER_DEFINITION: WidgetSource = widget_source!(Definition);

/// Where the button at a field's end is defined and placed.
pub const BUTTON_DEFINITION: WidgetSource = widget_source!(Definition);

const HIT_TEST: WidgetSource = widget_source!(HitTest);
const ACTION: WidgetSource = widget_source!(Action);

const SOURCES: [WidgetSource; 4] = [PICKER_DEFINITION, DRAW, HIT_TEST, ACTION];

/// What **Point at...** says about the button at a field's end standing at
/// `area`, when the point is on it. Answers whether it was.
pub fn inspect_button(
    hierarchy: &mut Hierarchy,
    area: Rect,
    kind: Kind,
    words: &Words,
    x: f64,
    y: f64,
) -> bool {
    if !area.holds(x, y) {
        return false;
    }
    hierarchy.push_rect(
        words.choose(kind),
        "button",
        true,
        area,
        &[BUTTON_DEFINITION, BUTTON_DRAW],
    );
    true
}

impl Picker {
    /// Populates Point at... hierarchy for the open picker at (x, y); returns false when off-picker
    /// so the window handles hit-testing as if closed.
    pub fn inspect(&self, hierarchy: &mut Hierarchy, layout: &Layout, x: f64, y: f64) -> bool {
        if !self.is_open()
            || !popover::inspect(
                hierarchy,
                &layout.placed,
                self.words().picker(self.kind()),
                x,
                y,
                &[popover::POPOVER_DEFINITION, popover::POPOVER_DRAW],
            )
        {
            return false;
        }
        let words = self.words();
        for bar in [layout.vertical, layout.horizontal] {
            if bar.is_shown() && bar.track.holds(x, y) {
                hierarchy.push_rect(
                    words.picker(self.kind()),
                    "scrollbar",
                    true,
                    bar.track,
                    &[PICKER_DEFINITION, crate::scrollbar::DRAW, HIT_TEST, ACTION],
                );
                return true;
            }
        }
        if !layout.viewport.holds(x, y) {
            // The padding round a scrolled viewport, where nothing shows.
            return true;
        }
        if layout.calendar.holds(x, y) {
            hierarchy.push_rect(&words.calendar, "grid", true, layout.calendar, &SOURCES);
            if layout.title.holds(x, y) {
                hierarchy.push_rect(
                    words.month_title(self.shown()),
                    "heading",
                    false,
                    layout.title,
                    &SOURCES,
                );
            } else if let Some((day, area)) =
                layout.weekdays.iter().find(|(_, area)| area.holds(x, y))
            {
                hierarchy.push_rect(&words.days[day.index()], "text", false, *area, &SOURCES);
            } else if let Some(target) = layout.target_at(x, y) {
                self.name(hierarchy, layout, target);
            }
        } else if layout.clock.holds(x, y) {
            hierarchy.push_rect(&words.clock, "group", false, layout.clock, &SOURCES);
            if let Some(target) = layout.target_at(x, y) {
                self.name(hierarchy, layout, target);
            }
        }
        true
    }

    fn name(&self, hierarchy: &mut Hierarchy, layout: &Layout, target: Target) {
        let Some(area) = layout.area(target) else {
            return;
        };
        let words = self.words();
        let enabled = self.enabled(target);
        let (label, role) = match target {
            Target::Previous => (words.previous_month.clone(), "button"),
            Target::Next => (words.next_month.clone(), "button"),
            Target::Today => (words.today.clone(), "button"),
            Target::Day(day) => {
                let mut label = words.day_name(day);
                if day == self.today() {
                    label = format!("{label} — {}", words.today);
                }
                (label, "cell")
            }
            Target::Unit(unit) => (
                format!("{} {}", words.unit(unit), self.unit_text(unit)),
                "spin-button",
            ),
            Target::Up(unit) => (
                format!("{}: {}", words.unit(unit), words.increase),
                "button",
            ),
            Target::Down(unit) => (
                format!("{}: {}", words.unit(unit), words.decrease),
                "button",
            ),
        };
        hierarchy.push_rect(label, role, enabled, area, &SOURCES);
    }

    /// The points a window's inventory asks **Point at...** about for the
    /// open picker: the middle of everything on it.
    #[must_use]
    pub fn probes(&self, layout: &Layout) -> Vec<(f64, f64)> {
        if !self.is_open() {
            return Vec::new();
        }
        let middle = |area: Rect| (f64::from(area.centre_x()), f64::from(area.centre_y()));
        let shown = |area: &Rect| !area.is_empty() && layout.viewport.intersect(*area) == *area;
        let mut points = vec![middle(layout.placed.panel)];
        points.extend(
            std::iter::once(layout.title)
                .chain(layout.weekdays.iter().map(|(_, area)| *area))
                .chain(
                    layout
                        .targets()
                        .into_iter()
                        .filter_map(|target| layout.area(target)),
                )
                .filter(shown)
                .map(middle),
        );
        points.extend(
            [layout.vertical, layout.horizontal]
                .into_iter()
                .filter(|bar| bar.is_shown())
                .map(|bar| middle(bar.thumb)),
        );
        points
    }
}

#[cfg(test)]
mod tests {
    use super::inspect_button;
    use crate::date_picker::{
        button, Date, Kind, Picker, Target, Time, Unit, Value, Weekday, Words,
    };
    use crate::geom::Rect;
    use crate::widget::{Hierarchy, WidgetInspectionPayload};

    const WINDOW: Rect = Rect::new(0, 0, 640, 480);
    const FIELD: Rect = Rect::new(24, 24, 260, 30);

    fn opened(kind: Kind) -> Picker {
        let mut picker = Picker::new(kind).with_first_weekday(Weekday::Monday);
        picker.open(
            Value {
                date: Date::new(2026, 10, 14).unwrap(),
                time: Time::new(7, 30, 0).unwrap(),
            },
            Date::new(2026, 10, 4).unwrap(),
        );
        picker
    }

    fn answer(
        picker: &Picker,
        layout: &crate::date_picker::Layout,
        area: Rect,
    ) -> WidgetInspectionPayload {
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        let mut hierarchy = Hierarchy::new();
        assert!(picker.inspect(&mut hierarchy, layout, x, y));
        hierarchy.finish(x, y).expect("an answer")
    }

    fn said(answer: &WidgetInspectionPayload) -> Vec<(&str, &str)> {
        answer
            .nodes
            .iter()
            .map(|node| (node.label.as_str(), node.role))
            .collect()
    }

    #[test]
    fn a_day_is_named_for_the_day_it_is() {
        let picker = opened(Kind::Date);
        let layout = picker.layout(FIELD, WINDOW);
        let today = layout
            .area(Target::Day(Date::new(2026, 10, 4).unwrap()))
            .unwrap();
        assert_eq!(
            said(&answer(&picker, &layout, today)),
            [
                ("Calendar", "popover"),
                ("Calendar", "grid"),
                ("Sunday, 4 October 2026 — Today", "cell"),
            ]
        );
        assert_eq!(
            said(&answer(&picker, &layout, layout.title))[2],
            ("October 2026", "heading")
        );
        assert_eq!(
            said(&answer(&picker, &layout, layout.previous))[2],
            ("Previous month", "button")
        );
        let names = answer(&picker, &layout, layout.weekdays[0].1);
        assert_eq!(said(&names)[2], ("Monday", "text"));
        for source in names.nodes.iter().flat_map(|node| &node.sources) {
            assert!(
                seeddesk_app_ui::build_identity::in_shared_crate(&source.path()),
                "{}",
                source.path()
            );
        }
    }

    #[test]
    fn the_clock_is_spin_buttons_and_the_buttons_that_count_them() {
        let picker = opened(Kind::DateTime { seconds: false });
        let layout = picker.layout(FIELD, WINDOW);
        let hours = layout.segment(Unit::Hours).unwrap();
        assert_eq!(
            said(&answer(&picker, &layout, hours.value)),
            [
                ("Calendar and clock", "popover"),
                ("Clock", "group"),
                ("Hours 07", "spin-button"),
            ]
        );
        assert_eq!(
            said(&answer(
                &picker,
                &layout,
                layout.segment(Unit::Minutes).unwrap().down
            ))[2],
            ("Minutes: one less", "button")
        );
    }

    #[test]
    fn a_point_off_the_picker_is_the_windows_to_answer() {
        let mut picker = opened(Kind::Date);
        let layout = picker.layout(FIELD, WINDOW);
        let mut hierarchy = Hierarchy::new();
        assert!(!picker.inspect(&mut hierarchy, &layout, 1.0, 1.0));
        assert!(hierarchy.finish(1.0, 1.0).is_none());
        let probes = picker.probes(&layout);
        assert!(probes.len() > 42, "every day is asked about");
        assert!(probes.iter().all(|(x, y)| layout.placed.holds(*x, *y)));
        picker.close();
        assert!(picker.probes(&layout).is_empty());
        let (x, y) = (
            f64::from(layout.today.centre_x()),
            f64::from(layout.today.centre_y()),
        );
        assert!(
            !picker.inspect(&mut Hierarchy::new(), &layout, x, y),
            "a closed picker says nothing"
        );
    }

    #[test]
    fn a_scrolled_picker_names_its_scrollbar_and_only_what_shows() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                text_size: TextSize::LARGEST,
                ..appearance::Preferences::default()
            },
            ..Snapshot::default()
        });
        let field = Rect::new(24, 220, 260, 30);
        let picker = opened(Kind::Date);
        let layout = picker.layout(field, WINDOW);
        assert!(layout.vertical.is_shown());
        assert_eq!(
            said(&answer(&picker, &layout, layout.vertical.thumb)),
            [("Calendar", "popover"), ("Calendar", "scrollbar")]
        );
        // The padding below the viewport hides the rest of the weeks.
        let below = Rect::new(layout.viewport.x + 4, layout.viewport.bottom() + 1, 2, 2);
        assert_eq!(
            said(&answer(&picker, &layout, below)),
            [("Calendar", "popover")]
        );
        let probes = picker.probes(&layout);
        for (x, y) in &probes {
            assert!(
                layout.viewport.holds(*x, *y)
                    || layout.vertical.thumb.holds(*x, *y)
                    || (*x, *y) == layout.placed.panel.middle()
            );
        }
        let hidden = layout
            .cells
            .iter()
            .filter(|cell| layout.viewport.intersect(**cell) != **cell)
            .count();
        assert!(hidden > 0, "some weeks are scrolled out of view");
        assert!(probes.len() < 1 + 1 + 7 + 2 + 42 + 1 + 1);
    }

    #[test]
    fn the_button_at_a_fields_end_says_what_it_opens() {
        let area = button(FIELD);
        let (x, y) = (f64::from(area.centre_x()), f64::from(area.centre_y()));
        for (kind, label) in [
            (Kind::Date, "Choose a date"),
            (Kind::DateTime { seconds: true }, "Choose a date"),
            (Kind::Time { seconds: false }, "Choose a time"),
        ] {
            let mut hierarchy = Hierarchy::new();
            assert!(inspect_button(
                &mut hierarchy,
                area,
                kind,
                &Words::english(),
                x,
                y
            ));
            let answer = hierarchy.finish(x, y).unwrap();
            assert_eq!(said(&answer), [(label, "button")]);
        }
        assert!(!inspect_button(
            &mut Hierarchy::new(),
            area,
            Kind::Date,
            &Words::english(),
            f64::from(FIELD.x + 2),
            y
        ));
    }
}
