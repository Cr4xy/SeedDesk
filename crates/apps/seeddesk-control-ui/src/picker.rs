//! At most one picker is open at a time (opened via its button or Alt+Down), capturing all keys and
//! rendering above all rows; typed or picked changes emit `Action::Edit`.

use crate::form::{Action, App, Key, Row, RowKind};
use crate::shared::date_picker::{self, Kind, Layout, Picker, Response, Value, Weekday, Words};
use crate::shared::geom::Rect;
use crate::shared::keys::Key as Shared;
use crate::shared::localtime::TimeZone;
use crate::theme;
use seeddesk_ui::{ButtonState, TextFieldKey, TextFieldModifiers};

/// Holds a picker field's text and kind, plus optional per-window locale overrides
/// (`first_weekday`, `words`) when a window differs from the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PickerRow {
    pub value: String,
    pub kind: Kind,
    pub first_weekday: Option<Weekday>,
    pub words: Option<Words>,
}

impl Row {
    pub fn picker(id: &str, label: impl Into<String>, value: &str, kind: Kind) -> Self {
        Self {
            id: id.into(),
            action_id: None,
            personal: false,
            label: label.into(),
            command: None,
            kind: RowKind::Picker(Box::new(PickerRow {
                value: value.into(),
                kind,
                first_weekday: None,
                words: None,
            })),
            enabled: true,
            group: None,
            indent: 0,
        }
    }

    #[must_use]
    pub fn week_starting(mut self, first: Weekday) -> Self {
        if let RowKind::Picker(row) = &mut self.kind {
            row.first_weekday = Some(first);
        }
        self
    }

    #[must_use]
    pub fn saying(mut self, words: Words) -> Self {
        if let RowKind::Picker(row) = &mut self.kind {
            row.words = Some(words);
        }
        self
    }
}

impl App {
    /// The box under a row's words. A number's is only as wide as a number, its unit and its
    /// arrows need together.
    pub fn field_box(&self, row: &Row, rect: Rect) -> Rect {
        let width = if matches!(row.kind, RowKind::Number(_)) {
            rect.width.min(theme::number_width())
        } else {
            rect.width
        };
        Rect::new(
            rect.x,
            rect.y + self.label_height(row) + theme::field_gap(),
            width,
            theme::field_height(),
        )
    }

    pub fn field_text_box(&self, row: &Row, rect: Rect) -> Rect {
        let field = self.field_box(row, rect);
        let words = field.inset_xy(theme::row_padding(), 0);
        if matches!(row.kind, RowKind::Picker(_)) {
            let button = date_picker::button(field);
            Rect::new(words.x, words.y, (button.x - words.x).max(0), words.height)
        } else {
            words
        }
    }

    pub fn picker_button(&self, index: usize, rect: Rect) -> Option<Rect> {
        let row = self.view.rows.get(index)?;
        matches!(row.kind, RowKind::Picker(_))
            .then(|| date_picker::button(self.field_box(row, rect)))
    }

    pub fn open_picker(&self) -> Option<(&Picker, Layout)> {
        let (id, picker) = self.picker.as_ref()?;
        let (index, rect) = self
            .layout()
            .into_iter()
            .find(|(index, _)| &self.view.rows[*index].id == id)?;
        let anchor = self.field_box(&self.view.rows[index], rect);
        if self.visible_rect(anchor).is_empty() {
            return None;
        }
        let window = Rect::new(0, 0, self.width, self.height);
        Some((picker, picker.layout(anchor, window)))
    }

    pub fn open_picker_at(&mut self, id: &str, now: Value) -> bool {
        let Some(index) = self.view.rows.iter().position(|row| row.id == id) else {
            return false;
        };
        let row = &self.view.rows[index];
        let RowKind::Picker(spec) = &row.kind else {
            return false;
        };
        if !self.enabled(row) {
            return false;
        }
        let mut picker = Picker::new(spec.kind);
        if let Some(first) = spec.first_weekday {
            picker = picker.with_first_weekday(first);
        }
        if let Some(words) = &spec.words {
            picker = picker.with_words(words.clone());
        }
        let Some(field) = self.fields.get(id) else {
            return false;
        };
        picker.open_from(field, &spec.kind, now);
        // It opens from its whole field, not from a piece the form's edge cuts off.
        self.scroll_to(index);
        self.focus = Some(id.to_owned());
        self.pressed = None;
        self.picker = Some((id.to_owned(), picker));
        true
    }

    fn respond(&mut self, response: Response) -> bool {
        let Some((id, picker)) = self.picker.take() else {
            return false;
        };
        let kind = picker.kind();
        let mut edited = None;
        if let Some(field) = self.fields.get_mut(&id) {
            if picker.apply(response, field, &kind) {
                edited = Some(field.text().to_owned());
            }
        }
        if let Some(value) = edited {
            self.send(Action::Edit {
                id: id.clone(),
                value,
            });
        }
        if picker.is_open() {
            self.picker = Some((id, picker));
        }
        response.redraw()
    }

    pub(crate) fn picker_press(&mut self, x: f64, y: f64) -> Option<bool> {
        if self.picker.is_some() {
            let Some((_, layout)) = self.open_picker() else {
                // Its row scrolled away or went: so did the picker.
                self.picker = None;
                return None;
            };
            let response = self.picker.as_mut()?.1.press(&layout, x, y);
            self.respond(response);
            return Some(true);
        }
        let (index, rect) = self.row_at(x, y)?;
        let button = self.picker_button(index, rect)?;
        if !button.holds(x, y) || !self.enabled(&self.view.rows[index]) {
            return None;
        }
        let id = self.view.rows[index].id.clone();
        Some(self.open_picker_at(&id, Value::now(&TimeZone::local())))
    }

    pub(crate) fn picker_release(&mut self) -> bool {
        self.picker
            .as_mut()
            .is_some_and(|(_, picker)| picker.release())
    }

    pub(crate) fn picker_hover(&mut self, at: Option<(f64, f64)>) -> bool {
        let Some((_, layout)) = self.open_picker() else {
            return false;
        };
        self.picker
            .as_mut()
            .is_some_and(|(_, picker)| picker.hover(&layout, at))
    }

    /// Forwards wheel events to an open picker when hovered and swallows them elsewhere so the form
    /// cannot scroll the anchor field out from under the picker.
    pub(crate) fn picker_wheel(&mut self, rows: isize) -> Option<bool> {
        self.picker.as_ref()?;
        let (Some((_, layout)), Some((x, y))) = (self.open_picker(), self.pointer) else {
            return Some(false);
        };
        let notches = i32::try_from(rows.signum()).unwrap_or(0);
        let response = self.picker.as_mut()?.1.wheel(&layout, x, y, notches);
        Some(self.respond(response))
    }

    pub(crate) fn picker_key(
        &mut self,
        key: Key,
        modifiers: TextFieldModifiers,
        typed: Option<&str>,
    ) -> Option<bool> {
        if self.picker.is_none() {
            if key == Key::Down {
                let (press, symbol) =
                    crate::shared::commands::press(Shared::Down, typed, modifiers);
                return self.table_key(&press, symbol);
            }
            return None;
        }
        let shared = match key {
            Key::Tab(_) => Shared::Tab,
            Key::Up => Shared::Up,
            Key::Down => Shared::Down,
            Key::PageUp => Shared::PageUp,
            Key::PageDown => Shared::PageDown,
            Key::Home | Key::Field(TextFieldKey::Home) => Shared::Home,
            Key::End | Key::Field(TextFieldKey::End) => Shared::End,
            Key::Field(TextFieldKey::Left) => Shared::Left,
            Key::Field(TextFieldKey::Right) => Shared::Right,
            Key::Enter => Shared::Enter,
            Key::Escape => Shared::Escape,
            Key::Character => Shared::Character,
            // An open picker has the keys: nothing reaches the field under it.
            Key::Field(_) => return Some(true),
        };
        let modifiers = TextFieldModifiers {
            shift: modifiers.shift || key == Key::Tab(true),
            ..modifiers
        };
        let response = self.picker.as_mut()?.1.key(shared, modifiers, typed);
        self.respond(response);
        Some(true)
    }

    pub fn picker_button_state(&self, index: usize, button: Rect) -> ButtonState {
        let row = &self.view.rows[index];
        ButtonState::from_pointer(
            self.enabled(row),
            self.pointer_on_rows()
                .is_some_and(|(x, y)| button.holds(x, y)),
            false,
        )
    }

    pub fn picker_open_on(&self, id: &str) -> bool {
        self.picker.as_ref().is_some_and(|(open, _)| open == id)
    }
}

#[cfg(test)]
mod tests {
    use crate::form::{Action, App, Model, Row, View};
    use crate::shared::date_picker::{Date, Kind, Target, Time, Unit, Value};
    use crate::shared::field_input::Host;
    use crate::shared::text::Text;
    use crate::theme::Style;
    use seeddesk_ui::TextFieldModifiers;

    struct Quiet(View);
    impl Model for Quiet {
        fn view(&self) -> View {
            self.0.clone()
        }
        fn action(&mut self, _: Action) {}
        fn refresh(&mut self) {}
    }

    const KIND: Kind = Kind::DateTime { seconds: true };

    fn app(value: &str) -> App {
        let view = View {
            title: "Date & Time".into(),
            rows: vec![
                Row::text("scope", "These settings affect the whole machine."),
                Row::picker("manual", "Manual date and time", value, KIND),
                Row::check("set", "Set date and time", false, true),
            ],
            notice: None,
        };
        let mut app = App::new(
            Text::new().unwrap(),
            "Date & Time",
            Box::new(Quiet(view)),
            Box::new(|| {}),
            Style::WINDOW,
        );
        app.resized(640, 560);
        app
    }

    fn now() -> Value {
        Value {
            date: Date::new(2026, 10, 4).unwrap(),
            time: Time::new(14, 23, 35).unwrap(),
        }
    }

    fn button(app: &App) -> (f64, f64) {
        let (index, rect) = app.layout()[1];
        let area = app
            .picker_button(index, rect)
            .expect("the row has a button");
        (f64::from(area.centre_x()), f64::from(area.centre_y()))
    }

    #[test]
    fn the_button_opens_the_picker_at_the_field_and_a_pick_reaches_the_model_as_an_edit() {
        let mut app = app("2026-10-14 07:30:00");
        let (x, y) = button(&app);
        assert_eq!(app.picker_press(x, y), Some(true));
        // The press opens it at now on the session's clock; the test opens
        // it again at a moment of its own.
        app.picker = None;
        assert!(app.open_picker_at("manual", now()));
        assert!(app.picker_open_on("manual"));
        let (picker, layout) = app.open_picker().expect("it stands below its field");
        assert_eq!(picker.value().date, Date::new(2026, 10, 14).unwrap());
        assert!(layout.placed.panel.y >= layout.placed.anchor.bottom());
        let day = layout
            .area(Target::Day(Date::new(2026, 10, 16).unwrap()))
            .unwrap();
        let sent = app.sequence;
        assert!(app.press(f64::from(day.centre_x()), f64::from(day.centre_y())));
        assert_eq!(app.fields["manual"].text(), "2026-10-16 07:30:00");
        assert!(app.sequence > sent, "the pick went to the model as an edit");
        let (_, layout) = app.open_picker().unwrap();
        let up = layout.segment(Unit::Minutes).unwrap().up;
        app.press(f64::from(up.centre_x()), f64::from(up.centre_y()));
        app.release(f64::from(up.centre_x()), f64::from(up.centre_y()));
        assert_eq!(app.fields["manual"].text(), "2026-10-16 07:31:00");
        assert!(app.key(crate::form::Key::Enter, TextFieldModifiers::default(), None));
        assert!(app.open_picker().is_none(), "Enter puts it away");
        assert_eq!(app.fields["manual"].text(), "2026-10-16 07:31:00");
    }

    #[test]
    fn an_open_picker_has_the_keys_and_escape_puts_the_field_back() {
        let mut app = app("2026-10-14 07:30:00");
        assert!(app.open_picker_at("manual", now()));
        assert!(
            app.text_field().is_none(),
            "no key reaches the field under it"
        );
        let plain = TextFieldModifiers::default();
        use crate::form::Key;
        use seeddesk_ui::TextFieldKey;
        app.key(Key::Field(TextFieldKey::Right), plain, None);
        app.key(Key::Character, plain, Some(" "));
        assert_eq!(app.fields["manual"].text(), "2026-10-15 07:30:00");
        app.key(Key::Tab(false), plain, None);
        app.key(Key::Tab(false), plain, None);
        app.key(Key::Character, plain, Some("0"));
        app.key(Key::Character, plain, Some("9"));
        assert_eq!(app.fields["manual"].text(), "2026-10-15 09:30:00");
        assert!(
            app.key(Key::Escape, plain, None),
            "the window does not close"
        );
        assert!(app.open_picker().is_none());
        assert_eq!(app.fields["manual"].text(), "2026-10-14 07:30:00");
        assert!(
            !app.key(Key::Escape, plain, None),
            "a second Escape is the window's"
        );
    }

    #[test]
    fn alt_down_opens_the_picker_of_the_row_with_the_keys() {
        let mut app = app("");
        let plain = TextFieldModifiers::default();
        app.focus = Some("manual".to_owned());
        assert_eq!(app.picker_key(crate::form::Key::Down, plain, None), None);
        let alt = TextFieldModifiers { alt: true, ..plain };
        assert_eq!(
            app.picker_key(crate::form::Key::Down, alt, None),
            Some(true)
        );
        assert!(app.picker_open_on("manual"));
        assert_eq!(
            app.fields["manual"].text(),
            "",
            "an empty field stays empty until a pick"
        );
    }

    #[test]
    fn the_fields_words_and_presses_keep_off_its_button() {
        let mut app = app("2026-10-14 07:30:00");
        let (index, rect) = app.layout()[1];
        let button = app.picker_button(index, rect).unwrap();
        let words = app.field_text_box(&app.view.rows[index], rect);
        assert!(words.right() <= button.x);
        let (x, y) = (f64::from(button.centre_x()), f64::from(button.centre_y()));
        assert!(
            !app.focus_text_field_at(x, y),
            "the button is no place for a caret"
        );
        assert!(app.focus_text_field_at(f64::from(words.x + 4), f64::from(words.centre_y())));
        assert_eq!(app.text_field().unwrap().area, words);
    }

    #[test]
    fn the_wheel_over_an_open_picker_is_the_pickers_and_the_form_stays_put() {
        let mut app = app("2026-10-14 07:30:00");
        assert!(app.open_picker_at("manual", now()));
        let (_, layout) = app.open_picker().unwrap();
        let grid = layout.grid;
        app.pointer_moved(f64::from(grid.centre_x()), f64::from(grid.centre_y()));
        assert!(app.scroll_by(3));
        assert_eq!(
            app.open_picker().unwrap().0.shown(),
            Date::new(2026, 11, 1).unwrap()
        );
        app.pointer_moved(1.0, 1.0);
        assert!(!app.scroll_by(3), "off the picker the wheel does nothing");
        assert_eq!(
            app.scroll.offset(),
            0,
            "and the form did not scroll under it"
        );
    }

    #[test]
    fn slow_touchpad_strokes_add_up_over_the_calendar_and_each_clock_part_alone() {
        use crate::shared::scroll_view::Wheel;
        let quarter = f64::from(crate::theme::row_height()) / 4.0;
        let mut app = app("2026-10-14 07:30:00");
        assert!(app.open_picker_at("manual", now()));
        let (_, layout) = app.open_picker().unwrap();
        let grid = layout.grid;
        let first = layout.segments[0];
        let second = layout.segments[1];
        let shown = app.open_picker().unwrap().0.shown();
        app.pointer_moved(f64::from(grid.centre_x()), f64::from(grid.centre_y()));
        for _ in 0..3 {
            assert!(!app.wheel(Wheel::pixels(quarter)));
        }
        assert_eq!(app.open_picker().unwrap().0.shown(), shown);
        assert!(app.wheel(Wheel::pixels(quarter)), "a whole row turns it");
        assert_eq!(
            app.open_picker().unwrap().0.shown(),
            Date::new(2026, 11, 1).unwrap()
        );

        // Three quarters over the calendar never finish a clock part's row.
        for _ in 0..3 {
            app.wheel(Wheel::pixels(quarter));
        }
        let value = app.open_picker().unwrap().0.value();
        app.pointer_moved(
            f64::from(first.value.centre_x()),
            f64::from(first.value.centre_y()),
        );
        assert!(!app.wheel(Wheel::pixels(quarter)));
        assert_eq!(app.open_picker().unwrap().0.value(), value);
        for _ in 0..2 {
            app.wheel(Wheel::pixels(quarter));
        }
        assert_eq!(app.open_picker().unwrap().0.value(), value);
        app.pointer_moved(
            f64::from(second.value.centre_x()),
            f64::from(second.value.centre_y()),
        );
        app.wheel(Wheel::pixels(quarter));
        assert_eq!(
            app.open_picker().unwrap().0.value(),
            value,
            "nor does one part's stroke finish in the next"
        );
        for _ in 0..3 {
            app.wheel(Wheel::pixels(quarter));
        }
        assert_ne!(app.open_picker().unwrap().0.value(), value);
        assert_eq!(app.scroll.offset(), 0, "the form never moved under it");
    }

    #[test]
    fn a_press_off_the_picker_puts_it_away_and_does_nothing_more() {
        let mut app = app("2026-10-14 07:30:00");
        assert!(app.open_picker_at("manual", now()));
        let (index, rect) = app.layout()[2];
        assert_eq!(app.view.rows[index].id, "set");
        let (_, layout) = app.open_picker().unwrap();
        let spot = (rect.x..rect.right())
            .map(|x| (f64::from(x), f64::from(rect.bottom() - 2)))
            .find(|(x, y)| !layout.placed.holds(*x, *y))
            .expect("a part of the button left in view");
        app.press(spot.0, spot.1);
        assert!(app.open_picker().is_none());
        assert!(app.pressed.is_none(), "the button under it was not pressed");
    }
}
