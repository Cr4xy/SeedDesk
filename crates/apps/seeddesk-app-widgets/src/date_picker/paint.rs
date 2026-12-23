//! Draws the popover and field button using hover-only quiet buttons for arrows and clock steppers
//! so the calendar does not read as a grid of buttons; chosen days are filled, today is ringed, and
//! keyboard focus is outlined.

use seeddesk_ui::ButtonState;

use super::layout::{Layout, Target};
use super::value::Kind;
use super::{Part, Picker};
use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::controls::{self, ButtonEdge, ButtonStyle, Look};
use crate::dialog::{self, DialogStyle};
use crate::geom::Rect;
use crate::icon::{self, Common, Picture, Sketch};
use crate::looks;
use crate::popover;
use crate::scrollbar::Look as BarLook;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::WidgetSource;
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const BUTTON_DRAW: WidgetSource = widget_source!(Draw);

#[must_use]
pub fn button(field: Rect) -> Rect {
    let side = field.height.min(field.width / 2).max(0);
    Rect::new(field.right() - side, field.y, side, field.height)
}

/// Text area inside the field minus the trailing picker button and inner padding; pass this both as
/// the field box content rect and as the input's line-measurement area.
#[must_use]
pub fn button_text_area(field: Rect) -> Rect {
    let words = Rect::new(
        field.x,
        field.y,
        field.width - button(field).width,
        field.height,
    );
    controls::field_text_area(words)
}

fn quiet() -> ButtonStyle {
    ButtonStyle {
        edge: ButtonEdge::Flat {
            radius: theme::role_radius(),
        },
        ..ButtonStyle::standard(Look::Plain)
    }
}

/// Draws the trailing calendar (date/datetime) or clock (time-only) button at `area`, using its
/// pressed face while `open` is true.
pub fn paint_button(canvas: &mut Canvas, area: Rect, kind: Kind, state: ButtonState, open: bool) {
    let _control = crate::shown_text::control();
    if area.is_empty() {
        return;
    }
    let state = if open && state != ButtonState::Disabled {
        ButtonState::Pressed
    } else {
        state
    };
    let mark = Mark::of(kind);
    controls::quiet_button(
        canvas,
        area.inset(3),
        &quiet(),
        state,
        |canvas, area, colour| {
            icon::draw(
                canvas,
                area.inset(area.height.min(area.width) / 8),
                &mark,
                colour,
            );
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Mark {
    Calendar,
    Clock,
}

impl Mark {
    const fn of(kind: Kind) -> Self {
        if kind.has_date() {
            Self::Calendar
        } else {
            Self::Clock
        }
    }
}

/// How wide the strokes of the button's pictures are, as the common set's.
const LINE: f64 = 0.09;

impl Picture for Mark {
    fn sketch(&self, sketch: &mut Sketch) {
        match self {
            Self::Calendar => {
                sketch.frame((0.14, 0.22), (0.86, 0.86), LINE);
                sketch.block((0.14, 0.22), (0.86, 0.40), 0.0);
                sketch.stroke(&[(0.34, 0.10), (0.34, 0.28)], LINE);
                sketch.stroke(&[(0.66, 0.10), (0.66, 0.28)], LINE);
                for (x, y) in [
                    (0.33, 0.56),
                    (0.5, 0.56),
                    (0.67, 0.56),
                    (0.33, 0.72),
                    (0.5, 0.72),
                ] {
                    sketch.disc((x, y), 0.055);
                }
            }
            Self::Clock => {
                sketch.ring((0.5, 0.5), 0.37, LINE);
                sketch.stroke(&[(0.5, 0.26), (0.5, 0.5), (0.68, 0.6)], LINE);
            }
        }
    }
}

impl Picker {
    fn state(&self, target: Target) -> ButtonState {
        ButtonState::from_pointer(
            self.enabled(target),
            self.hovered() == Some(target),
            self.held() == Some(target),
        )
    }

    /// The open picker laid out at `layout`, over everything else in the
    /// window: draw it last.
    pub fn paint(&self, canvas: &mut Canvas, text: &Text, layout: &Layout) {
        if !self.is_open() || layout.placed.panel.is_empty() {
            return;
        }
        let _control = crate::shown_text::control();
        let style = self.style();
        if style.bevelled {
            dialog::paint_panel(canvas, layout.placed.panel, &DialogStyle::bevelled());
        } else {
            popover::paint(canvas, &layout.placed, &style.popover);
        }
        canvas.clipped(layout.viewport, |canvas| {
            if !layout.calendar.is_empty() {
                self.paint_calendar(canvas, text, layout);
            }
            if !layout.divider.is_empty() {
                canvas.fill(layout.divider, theme::role_divider());
            }
            if !layout.clock.is_empty() {
                self.paint_clock(canvas, text, layout);
            }
        });
        self.paint_scrollbars(canvas, layout);
    }

    fn paint_scrollbars(&self, canvas: &mut Canvas, layout: &Layout) {
        let scroll = self.scroll.get();
        for (bar, view) in [
            (layout.horizontal, scroll.across),
            (layout.vertical, scroll.down),
        ] {
            let look = view.look(BarLook::standard(), self.pointed_bar == Some(bar.axis()));
            if self.style().bevelled {
                bar.paint_raised(canvas, look, theme::bevel());
            } else {
                bar.paint(canvas, look);
            }
        }
    }

    fn paint_calendar(&self, canvas: &mut Canvas, text: &Text, layout: &Layout) {
        let words = self.words();
        for (target, area, picture) in [
            (Target::Previous, layout.previous, Common::ChevronLeft),
            (Target::Next, layout.next, Common::ChevronRight),
        ] {
            controls::quiet_button(
                canvas,
                area.inset(3),
                &self.style().quiet,
                self.state(target),
                |canvas, mark, colour| {
                    icon::draw(
                        canvas,
                        mark.inset(mark.height.min(mark.width) / 5),
                        &picture,
                        colour,
                    );
                },
            );
        }
        text.draw_in(
            canvas,
            layout.title,
            Align::Centre,
            &words.month_title(self.shown()),
            theme::text_size(),
            theme::role_text_strong(),
        );
        for (day, area) in &layout.weekdays {
            text.draw_in(
                canvas,
                *area,
                Align::Centre,
                &words.weekdays[day.index()],
                theme::small_text_size(),
                theme::role_text_muted(),
            );
        }
        let shown = self.shown();
        let chosen = self.kind().has_date().then_some(self.value().date);
        for (index, cell) in layout.cells.iter().enumerate() {
            let Some(day) = layout.day(index) else {
                continue;
            };
            let area = cell.inset(2);
            let target = Target::Day(day);
            let is_chosen = chosen == Some(day);
            let face = if is_chosen {
                Some(if self.held() == Some(target) {
                    theme::button_primary_pressed()
                } else {
                    theme::button_primary()
                })
            } else if self.held() == Some(target) {
                Some(theme::button_pressed())
            } else if self.hovered() == Some(target) {
                Some(theme::role_row_hovered())
            } else {
                None
            };
            let keyed = self.focus() == day && self.part() == Part::Days;
            let edge = if keyed {
                Some((2, theme::row_focused()))
            } else if day == self.today() && !is_chosen {
                Some((1, theme::button_primary()))
            } else {
                None
            };
            let day_look = looks::widget().corners(looks::rounded(theme::role_radius()));
            let day_look = match (face, edge) {
                (face, Some((width, colour))) => Some(
                    day_look
                        .rest(looks::colour(face.unwrap_or(theme::role_dialog())))
                        .edge(width, looks::colour(colour)),
                ),
                (Some(face), None) => Some(day_look.rest(looks::colour(face))),
                (None, None) => None,
            };
            if let Some(day_look) = day_look {
                looks::paint(canvas, 1.0, |canvas, theme| {
                    skin::button(
                        canvas,
                        theme,
                        looks::area(area),
                        &day_look,
                        skin::State::REST.focused(keyed),
                    );
                });
            }
            let in_month = day.year() == shown.year() && day.month() == shown.month();
            let ink = if is_chosen {
                theme::role_text_strong()
            } else if in_month {
                theme::role_text()
            } else {
                // A neighbouring month's day can still be chosen, so it is
                // quieter than this month's but as readable as any text.
                theme::role_text_muted()
            };
            text.draw_in(
                canvas,
                area,
                Align::Centre,
                &crate::regional::integer(day.day()),
                theme::text_size(),
                ink,
            );
        }
        controls::button(
            canvas,
            text,
            layout.today,
            &words.today,
            &self.style().button.focused(self.part() == Part::Today),
            self.state(Target::Today),
        );
    }

    fn paint_clock(&self, canvas: &mut Canvas, text: &Text, layout: &Layout) {
        let field = self.style().field;
        for segment in &layout.segments {
            let unit = segment.unit;
            for (target, area, picture) in [
                (Target::Up(unit), segment.up, Common::ChevronUp),
                (Target::Down(unit), segment.down, Common::ChevronDown),
            ] {
                controls::quiet_button(
                    canvas,
                    area.inset_xy(4, 1),
                    &self.style().quiet,
                    self.state(target),
                    |canvas, mark, colour| {
                        icon::draw(
                            canvas,
                            mark.inset(mark.height.min(mark.width) / 6),
                            &picture,
                            colour,
                        );
                    },
                );
            }
            controls::field_frame(
                canvas,
                segment.value,
                &field,
                self.part() == Part::Unit(unit),
                self.hovered() == Some(Target::Unit(unit)),
                1.0,
            );
            text.draw_in(
                canvas,
                segment.value,
                Align::Centre,
                &self.unit_text(unit),
                theme::text_size(),
                theme::role_text_strong(),
            );
        }
        for colon in &layout.colons {
            text.draw_in(
                canvas,
                *colon,
                Align::Centre,
                ":",
                theme::text_size(),
                theme::role_text_muted(),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{button, button_text_area, paint_button};
    use crate::canvas::Canvas;
    use crate::date_picker::{Date, Kind, Picker, Time, Value, Weekday};
    use crate::geom::Rect;
    use crate::text::Text;
    use crate::theme;
    use seeddesk_ui::ButtonState;

    const BACKGROUND: u32 = 0xff00_0000;
    const WINDOW: Rect = Rect::new(0, 0, 640, 480);
    const FIELD: Rect = Rect::new(24, 24, 260, 30);

    fn day(year: i64, month: u32, day: u32) -> Date {
        Date::new(year, month, day).unwrap()
    }

    fn painted(draw: impl FnOnce(&mut Canvas, &Text)) -> impl Fn(i32, i32) -> u32 {
        let frame = crate::test_harness::TestFrame::paint_text(
            WINDOW.width,
            WINDOW.height,
            Some(BACKGROUND),
            draw,
        )
        .keep();
        move |x, y| frame.pixel(x, y)
    }

    fn opened(kind: Kind) -> Picker {
        let mut picker = Picker::new(kind).with_first_weekday(Weekday::Monday);
        picker.open(
            Value {
                date: day(2026, 10, 14),
                time: Time::new(7, 30, 15).unwrap(),
            },
            day(2026, 10, 4),
        );
        picker
    }

    #[test]
    fn the_chosen_day_is_filled_today_is_ringed_and_the_keys_day_is_outlined() {
        let mut picker = opened(Kind::Date);
        // The keys on a day of their own, so the three marks stand apart.
        picker.key(
            crate::keys::Key::Right,
            seeddesk_ui::TextFieldModifiers::default(),
            None,
        );
        let layout = picker.layout(FIELD, WINDOW);
        let pixel = painted(|canvas, text| picker.paint(canvas, text, &layout));
        let panel = layout.placed.panel;
        assert_eq!(pixel(panel.centre_x(), panel.y), theme::role_dialog_edge());
        let chosen = layout.cell_of(day(2026, 10, 14)).unwrap().inset(2);
        assert_eq!(pixel(chosen.x + 3, chosen.y + 3), theme::button_primary());
        let today = layout.cell_of(day(2026, 10, 4)).unwrap().inset(2);
        assert_eq!(pixel(today.centre_x(), today.y), theme::button_primary());
        assert_eq!(
            pixel(today.x + 3, today.y + 3),
            theme::role_dialog(),
            "a ring, not a face"
        );
        let keys = layout.cell_of(day(2026, 10, 15)).unwrap().inset(2);
        assert_eq!(pixel(keys.centre_x(), keys.y), theme::row_focused());
        let plain = layout.cell_of(day(2026, 10, 20)).unwrap().inset(2);
        assert_eq!(pixel(plain.x + 3, plain.y + 3), theme::role_dialog());
        let written = (plain.x..plain.right())
            .any(|x| (plain.y..plain.bottom()).any(|y| pixel(x, y) != theme::role_dialog()));
        assert!(written, "every day says its number");
    }

    #[test]
    fn a_closed_picker_draws_nothing() {
        let mut picker = opened(Kind::Date);
        let layout = picker.layout(FIELD, WINDOW);
        picker.close();
        let pixel = painted(|canvas, text| picker.paint(canvas, text, &layout));
        let panel = layout.placed.panel;
        assert_eq!(pixel(panel.centre_x(), panel.centre_y()), BACKGROUND);
    }

    #[test]
    fn a_day_and_a_time_stand_side_by_side_with_the_clock_in_field_boxes() {
        let picker = opened(Kind::DateTime { seconds: true });
        let layout = picker.layout(FIELD, WINDOW);
        let pixel = painted(|canvas, text| picker.paint(canvas, text, &layout));
        let hours = layout.segments[0].value;
        assert_eq!(pixel(hours.x + 3, hours.centre_y()), theme::role_field());
        assert_eq!(
            pixel(layout.divider.x, layout.divider.centre_y()),
            theme::role_divider()
        );
        let written = (hours.x + 4..hours.right() - 4)
            .any(|x| (hours.y + 4..hours.bottom() - 4).any(|y| pixel(x, y) != theme::role_field()));
        assert!(written, "the hours say their number");
    }

    #[test]
    fn regional_calendar_and_clock_frames_remain_complete() {
        use crate::regional::{self, Language, Preferences, Region};
        for preferences in [
            Preferences {
                region: Some(Region::Germany),
                language: Language::German,
                ..Preferences::default()
            },
            Preferences {
                region: Some(Region::UnitedStates),
                ..Preferences::default()
            },
        ] {
            regional::with_preferences(&preferences, || {
                let picker = opened(Kind::DateTime { seconds: true });
                let layout = picker.layout(FIELD, WINDOW);
                let pixel = painted(|canvas, text| picker.paint(canvas, text, &layout));
                assert!(layout.placed.panel.right() <= WINDOW.right());
                assert!(layout.placed.panel.bottom() <= WINDOW.bottom());
                assert!(
                    (0..WINDOW.height).all(|y| (0..WINDOW.width).all(|x| pixel(x, y) >> 24 == 255))
                );
            });
        }
    }

    #[test]
    fn a_picker_too_tall_for_its_window_draws_inside_its_viewport_beside_its_scrollbar() {
        use seeddesk_ui::appearance::{self, Snapshot, TextSize};
        appearance::adopt(Snapshot {
            preferences: appearance::Preferences {
                text_size: TextSize::LARGEST,
                ..appearance::Preferences::default()
            },
            ..Snapshot::default()
        });
        // A field halfway down, with too little room below it or above it.
        let field = Rect::new(24, 220, 260, 30);
        let picker = opened(Kind::DateTime { seconds: true });
        let layout = picker.layout(field, WINDOW);
        assert!(layout.down.scrolls() && layout.vertical.is_shown());
        let pixel = painted(|canvas, text| picker.paint(canvas, text, &layout));
        let thumb = layout.vertical.thumb;
        assert_ne!(
            pixel(thumb.centre_x(), thumb.centre_y()),
            theme::role_dialog(),
            "the thumb is drawn"
        );
        // What scrolls stays inside the viewport: the panel's padding below it
        // is the pop-over's own face, even where a week runs on beneath it.
        let viewport = layout.viewport;
        let panel = layout.placed.panel;
        for y in viewport.bottom() + 1..panel.bottom() - 2 {
            for x in viewport.x..viewport.right() {
                assert_eq!(pixel(x, y), theme::role_dialog(), "({x}, {y})");
            }
        }
        let shown = layout
            .cells
            .iter()
            .find(|cell| viewport.intersect(**cell) == **cell)
            .copied()
            .unwrap();
        let written = (shown.x..shown.right())
            .any(|x| (shown.y..shown.bottom()).any(|y| pixel(x, y) != theme::role_dialog()));
        assert!(written, "a day in view says its number");
    }

    #[test]
    fn a_length_is_a_clock_alone() {
        let picker = opened(Kind::Length {
            longest: 24 * 3600,
            seconds: true,
        });
        let layout = picker.layout(FIELD, WINDOW);
        let pixel = painted(|canvas, text| picker.paint(canvas, text, &layout));
        assert!(layout.calendar.is_empty());
        let minutes = layout.segments[1].value;
        assert_eq!(
            pixel(minutes.x + 3, minutes.centre_y()),
            theme::role_field()
        );
    }

    #[test]
    fn the_button_takes_the_end_of_its_field_and_the_words_keep_off_it() {
        let opener = button(FIELD);
        assert_eq!(opener.right(), FIELD.right());
        assert_eq!(opener.height, FIELD.height);
        assert_eq!(opener.width, FIELD.height, "a square");
        let words = button_text_area(FIELD);
        assert!(words.right() <= opener.x);
        assert!(words.x > FIELD.x);
        for kind in [Kind::Date, Kind::Time { seconds: false }] {
            let pixel = painted(|canvas, _| {
                paint_button(canvas, opener, kind, ButtonState::Idle, false);
            });
            let marked = (opener.x..opener.right())
                .any(|x| (opener.y..opener.bottom()).any(|y| pixel(x, y) != BACKGROUND));
            assert!(marked, "{kind:?} carries its picture");
            let open = painted(|canvas, _| {
                paint_button(canvas, opener, kind, ButtonState::Idle, true);
            });
            assert_eq!(
                open(opener.x + 4, opener.centre_y()),
                theme::button_pressed(),
                "it looks held while its picker is open"
            );
        }
    }
}
