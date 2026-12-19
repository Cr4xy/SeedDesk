//! Bounded numeric input sharing Field editing and Range/Steps (matching sliders): formats with
//! regional mark, parses . or , without group separators, and leaves Left/Right/Home/End to Field.
//! Windows pass field() to shared field input and lay out Layout on paint and pointer input.

use seeddesk_ui::ButtonState;

use crate::canvas::Canvas;
use crate::controls::{self, ButtonEdge, ButtonStyle, FieldStyle, Look as ButtonLook};
use crate::field::Field;
use crate::geom::Rect;
use crate::icon_labels::{ICON_ASCENDING, ICON_DESCENDING};
use crate::keys::Key;
use crate::slider::{Range, Steps};
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{WidgetInteractionState, WidgetSource, WidgetValue};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

/// The role a **Point at...** answer and an inventory give a number field:
/// a text field's, which is the one role an inventory may state what is typed
/// in.
pub const ROLE: &str = "text-field";

pub const ARROW_ROLE: &str = "button";
pub const UP_LABEL: &str = "Increase";
pub const DOWN_LABEL: &str = "Decrease";

/// The most characters a number field holds: far past any number a person
/// types, and a stop for a key repeating into it.
pub const LIMIT: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Format {
    pub decimals: u8,
    /// The mark between the whole part and the decimals: the one the
    /// person's region writes unless a window names one of its own.
    pub mark: Option<char>,
    pub unit: &'static str,
    /// Whether the zeros at the end of the decimals are left off — `1.5`
    /// rather than `1.50`, `2` rather than `2.00` — for a number written at
    /// the length it needs rather than in a column of numbers.
    pub trimmed: bool,
}

impl Format {
    #[must_use]
    pub const fn whole() -> Self {
        Self {
            decimals: 0,
            mark: None,
            unit: "",
            trimmed: false,
        }
    }

    #[must_use]
    pub const fn decimals(decimals: u8) -> Self {
        Self {
            decimals,
            ..Self::whole()
        }
    }

    #[must_use]
    pub const fn with_unit(self, unit: &'static str) -> Self {
        Self { unit, ..self }
    }

    #[must_use]
    pub const fn trimmed(self) -> Self {
        Self {
            trimmed: true,
            ..self
        }
    }

    #[must_use]
    pub const fn with_mark(self, mark: char) -> Self {
        Self {
            mark: Some(mark),
            ..self
        }
    }

    #[must_use]
    pub fn decimal_mark(&self) -> char {
        self.mark.unwrap_or_else(regional_mark)
    }

    #[must_use]
    pub fn round(&self, value: f64) -> f64 {
        let scale = 10_f64.powi(i32::from(self.decimals));
        let rounded = (value * scale).round() / scale;
        if rounded == 0.0 {
            // Never "-0".
            0.0
        } else {
            rounded
        }
    }

    #[must_use]
    pub fn write(&self, value: f64) -> String {
        let mut written = format!("{:.*}", usize::from(self.decimals), self.round(value));
        if self.trimmed && written.contains('.') {
            let kept = written.trim_end_matches('0').trim_end_matches('.').len();
            written.truncate(kept);
        }
        let mark = self.decimal_mark();
        if mark == '.' {
            written
        } else {
            written.replace('.', mark.encode_utf8(&mut [0; 4]))
        }
    }

    /// The number `text` says, or nothing when it says none: digits with one
    /// decimal mark at most — this format's or the other of `.` and `,` — a
    /// sign before them, white space round them, and the unit after them.
    #[must_use]
    pub fn read(&self, text: &str) -> Option<f64> {
        let mut text = text.trim();
        if !self.unit.is_empty() {
            if let Some(number) = text.strip_suffix(self.unit) {
                text = number.trim_end();
            }
        }
        let (negative, digits) = match text.chars().next()? {
            sign @ ('-' | '\u{2212}' | '+') => (sign != '+', text[sign.len_utf8()..].trim_start()),
            _ => (false, text),
        };
        let mark = self.decimal_mark();
        let is_mark = |c: char| c == mark || c == '.' || c == ',';
        if digits.chars().filter(|c| is_mark(*c)).count() > 1
            || !digits.chars().any(|c| c.is_ascii_digit())
            || !digits.chars().all(|c| c.is_ascii_digit() || is_mark(c))
        {
            return None;
        }
        let plain: String = digits
            .chars()
            .map(|c| if is_mark(c) { '.' } else { c })
            .collect();
        let value: f64 = plain.parse().ok()?;
        let value = if negative { -value } else { value };
        value.is_finite().then_some(value)
    }
}

fn regional_mark() -> char {
    crate::regional::decimal_mark()
}

impl Default for Format {
    fn default() -> Self {
        Self::whole()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct NumberField {
    field: Field,
    value: f64,
    range: Range,
    steps: Steps,
    format: Format,
    blank: bool,
    adjustment: Option<(String, f64)>,
}

impl NumberField {
    #[must_use]
    pub fn new(value: f64, range: Range, steps: Steps, format: Format) -> Self {
        let mut number = Self {
            field: Field::default().with_limit(LIMIT),
            value: 0.0,
            range,
            steps,
            format,
            blank: false,
            adjustment: None,
        };
        number.value = number.settle(value);
        number.field.set(format.write(number.value));
        number
    }

    /// A field holding a whole number from `low` to `high`, stepped by one
    /// with the arrows and by ten with the Page keys.
    #[must_use]
    pub fn whole(value: i64, low: i64, high: i64) -> Self {
        Self::new(
            value as f64,
            Range::new(low as f64, high as f64).stepped(1.0),
            Steps {
                fine: 1.0,
                coarse: 10.0,
            },
            Format::whole(),
        )
    }

    /// Allows the field to start and stay empty: typed() returns None, commit() preserves empty,
    /// non-numeric input reverts to value, and arrows/wheel step from value.
    #[must_use]
    pub fn blank(mut self) -> Self {
        self.blank = true;
        self.field.set("");
        self
    }

    #[must_use]
    pub fn with_limit(mut self, limit: usize) -> Self {
        self.field = std::mem::take(&mut self.field).with_limit(limit);
        self
    }

    #[must_use]
    pub const fn value(&self) -> f64 {
        self.value
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.field.text().trim().is_empty()
    }

    pub fn clear(&mut self) -> bool {
        if !self.blank || self.field.is_empty() {
            return false;
        }
        self.field.set("");
        true
    }

    /// Insert numerical punctuation independently of bounds and output precision.
    /// Parsing and settlement happen after insertion, preserving selection and undo.
    pub fn insert(&mut self, typed: &str) -> bool {
        self.adjustment = None;
        let kept: String = typed
            .chars()
            .filter(|&c| {
                c.is_ascii_digit()
                    || c == ' '
                    || matches!(c, '.' | ',' | '-' | '+' | '\u{2212}')
                    || c == self.format.decimal_mark()
            })
            .collect();
        let changed = self.field.insert(&kept);
        self.record_adjustment();
        changed
    }

    fn record_adjustment(&mut self) {
        self.adjustment = self.format.read(self.field.text()).and_then(|read| {
            let settled = self.settle(read);
            (read != settled).then(|| (self.field.text().to_owned(), settled))
        });
    }

    /// Why a parsed number was fitted to this field's bounds or precision.
    /// The next edit clears the note, including edits through the underlying Field.
    pub fn adjustment_note(&self) -> Option<String> {
        let (text, value) = self.adjustment.as_ref()?;
        (text == self.field.text()).then(|| {
            let value = self.format.write(*value);
            let unit = if self.format.unit.is_empty() {
                String::new()
            } else {
                format!(" {}", self.format.unit)
            };
            format!("Changed to {value}{unit}, the nearest value allowed here.")
        })
    }

    #[must_use]
    pub fn text(&self) -> &str {
        self.field.text()
    }

    #[must_use]
    pub const fn field(&self) -> &Field {
        &self.field
    }

    pub fn field_mut(&mut self) -> &mut Field {
        self.adjustment = None;
        &mut self.field
    }

    #[must_use]
    pub const fn range(&self) -> Range {
        self.range
    }

    #[must_use]
    pub const fn steps(&self) -> Steps {
        self.steps
    }

    #[must_use]
    pub const fn format(&self) -> Format {
        self.format
    }

    /// `value` inside the limits, on the step, and rounded to the decimals
    /// this field writes — as long as rounding keeps it inside the limits.
    fn settle(&self, value: f64) -> f64 {
        let settled = self.range.settle(value);
        let rounded = self.format.round(settled);
        if self.range.settle(rounded) == rounded {
            rounded
        } else {
            settled
        }
    }

    fn show(&mut self) -> bool {
        let written = self.format.write(self.value);
        if self.field.text() == written {
            return false;
        }
        self.field.set(written);
        true
    }

    /// Sets and settles value, overwriting any typed text; returns whether value changed. Use only
    /// for external/model/undo updates, never while typing.
    pub fn set_value(&mut self, value: f64) -> bool {
        self.adjustment = None;
        let settled = self.settle(value);
        let changed = settled != self.value;
        self.value = settled;
        self.show();
        changed
    }

    pub fn set_range(&mut self, range: Range) -> bool {
        self.range = range;
        let value = self.value;
        self.set_value(value)
    }

    pub fn set_steps(&mut self, steps: Steps) {
        self.steps = steps;
    }

    pub fn set_format(&mut self, format: Format) -> bool {
        self.format = format;
        let value = self.value;
        self.set_value(value)
    }

    /// The number what is typed says, settled as it would be taken, or
    /// nothing while it says no number. A window that follows typing as it
    /// happens reads this.
    #[must_use]
    pub fn typed(&self) -> Option<f64> {
        self.format
            .read(self.field.text())
            .map(|value| self.settle(value))
    }

    #[must_use]
    pub fn is_valid(&self) -> bool {
        self.typed().is_some()
    }

    #[must_use]
    pub fn is_wrong(&self) -> bool {
        !self.is_empty() && !self.is_valid()
    }

    /// Commits typed text (Enter, Tab, or focus loss), reformats it, and reverts invalid text to
    /// the previous value; returns whether value changed.
    pub fn commit(&mut self) -> bool {
        self.record_adjustment();
        if self.blank && self.is_empty() {
            self.field.set("");
            return false;
        }
        let changed = match self.typed() {
            Some(value) => {
                let changed = value != self.value;
                self.value = value;
                changed
            }
            None => false,
        };
        self.show();
        if let Some((text, _)) = &mut self.adjustment {
            *text = self.field.text().to_owned();
        }
        changed
    }

    /// Reverts displayed text to value (Escape); returns whether visible text changed (unlike
    /// commit) so a window can handle an unconsumed Escape.
    pub fn revert(&mut self) -> bool {
        self.adjustment = None;
        if self.blank && self.is_empty() {
            return false;
        }
        self.show()
    }

    pub fn step(&mut self, by: f64) -> bool {
        let from = self.typed().unwrap_or(self.value);
        let stepped = self.settle(from + by);
        let changed = stepped != self.value;
        self.value = stepped;
        self.show();
        changed
    }

    pub fn key(&mut self, key: Key) -> Option<bool> {
        let by = match key {
            Key::Up => self.steps.fine,
            Key::Down => -self.steps.fine,
            Key::PageUp => self.steps.coarse,
            Key::PageDown => -self.steps.coarse,
            _ => return None,
        };
        Some(self.step(by))
    }

    /// Steps by fine step per wheel notch (positive notches = toward user = decrease); returns
    /// whether value changed.
    pub fn wheel(&mut self, notches: i32) -> bool {
        self.step(-f64::from(notches) * self.steps.fine)
    }

    /// Steps by fine step on arrow press; Part::Text is an intentional no-op left to shared field
    /// input. Returns whether value changed.
    pub fn press(&mut self, part: Part) -> bool {
        match part {
            Part::Up => self.step(self.steps.fine),
            Part::Down => self.step(-self.steps.fine),
            Part::Text => false,
        }
    }

    #[must_use]
    pub fn can_step(&self, part: Part) -> bool {
        let from = self.typed().unwrap_or(self.value);
        match part {
            Part::Up => self.settle(from + self.steps.fine) != from,
            Part::Down => self.settle(from - self.steps.fine) != from,
            Part::Text => true,
        }
    }

    #[must_use]
    pub fn inventory_value(&self) -> Option<WidgetValue> {
        self.field.inventory_value()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    /// The line the number is typed in, and its unit.
    Text,
    Up,
    Down,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NumberStyle {
    pub field: FieldStyle,
    pub unit: u32,
    pub invalid_edge: u32,
    pub arrows_width: i32,
    /// The arrows' faces under the pointer and while held; at rest only
    /// their marks are drawn.
    pub arrow: ButtonStyle,
}

impl NumberStyle {
    #[must_use]
    pub fn standard() -> Self {
        let field = FieldStyle::standard();
        Self {
            field,
            unit: theme::role_text_muted(),
            invalid_edge: theme::role_text_error(),
            arrows_width: seeddesk_ui::appearance::metric(18),
            arrow: ButtonStyle {
                edge: ButtonEdge::Flat {
                    radius: seeddesk_ui::appearance::theme::with(|t| {
                        t.shape.widgets.number_field_radius
                    }),
                },
                label: theme::role_text(),
                label_size: field.size,
                ..ButtonStyle::standard(ButtonLook::Plain)
            },
        }
    }

    #[must_use]
    pub fn with_field(mut self, field: FieldStyle) -> Self {
        self.field = field;
        self.arrow.label_size = field.size;
        self
    }

    #[must_use]
    pub fn scaled(self, scale: i32) -> Self {
        let scale = scale.max(1);
        Self {
            field: self.field.scaled(scale),
            arrows_width: self.arrows_width * scale,
            arrow: self.arrow.scaled(scale),
            ..self
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub frame: Rect,
    /// Typed text box; must be passed to crate::field_input::View so pointer clicks map to the
    /// rendered glyphs.
    pub content: Rect,
    pub unit: Rect,
    pub up: Rect,
    pub down: Rect,
}

impl Layout {
    #[must_use]
    pub fn new(area: Rect, text: &Text, format: &Format, style: &NumberStyle) -> Self {
        let inside = area.inset(style.field.edge_width.max(1));
        let (rest, arrows) = inside.split_right(style.arrows_width.min(inside.width.max(0) / 2));
        let half = arrows.height / 2;
        let up = Rect::new(arrows.x, arrows.y, arrows.width, half);
        let down = Rect::new(
            arrows.x,
            arrows.y + half,
            arrows.width,
            arrows.height - half,
        );
        let line = controls::field_text_area(Rect::new(
            area.x,
            area.y,
            rest.right() - area.x,
            area.height,
        ));
        let unit_width = if format.unit.is_empty() {
            0
        } else {
            (text.measure(format.unit, style.field.size) + controls::FIELD_TEXT_INSET)
                .min(line.width.max(0) / 2)
        };
        let (content, unit) = line.split_right(unit_width);
        Self {
            frame: area,
            content,
            unit,
            up,
            down,
        }
    }

    #[must_use]
    pub fn hit(&self, x: f64, y: f64) -> Option<Part> {
        if self.up.holds(x, y) {
            Some(Part::Up)
        } else if self.down.holds(x, y) {
            Some(Part::Down)
        } else if self.frame.holds(x, y) {
            Some(Part::Text)
        } else {
            None
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Look {
    pub enabled: bool,
    pub focused: bool,
    pub hovered: Option<Part>,
    pub pressed: Option<Part>,
}

impl Look {
    #[must_use]
    pub const fn enabled() -> Self {
        Self {
            enabled: true,
            focused: false,
            hovered: None,
            pressed: None,
        }
    }

    #[must_use]
    pub fn arrow(&self, part: Part, number: &NumberField) -> ButtonState {
        ButtonState::from_pointer(
            self.enabled && number.can_step(part),
            self.hovered == Some(part),
            self.pressed == Some(part),
        )
    }
}

pub fn paint(
    canvas: &mut Canvas,
    text: &Text,
    layout: &Layout,
    number: &NumberField,
    look: Look,
    style: &NumberStyle,
) {
    paint_hinted(canvas, text, layout, number, look, "", style);
}

/// Like paint, showing hint while the field is empty and unfocused.
pub fn paint_hinted(
    canvas: &mut Canvas,
    text: &Text,
    layout: &Layout,
    number: &NumberField,
    look: Look,
    hint: &str,
    style: &NumberStyle,
) {
    if layout.frame.is_empty() {
        return;
    }
    let mut field = style.field;
    if look.enabled {
        if number.is_wrong() {
            field.edge = style.invalid_edge;
            field.hovered_edge = style.invalid_edge;
            field.focused_edge = style.invalid_edge;
        }
        // A wrong number says so whether or not the field has the keys, in a
        // sunken box as much as an outlined one.
        controls::field_frame(
            canvas,
            layout.frame,
            &field,
            look.focused || number.is_wrong(),
            look.hovered.is_some(),
            1.0,
        );
    } else {
        controls::disabled_field_frame(canvas, layout.frame, &field);
    }
    let focused = look.enabled && look.focused;
    if number.field().is_empty() && (!focused || field.hint_with_keys) {
        let _unrecorded = crate::shown_text::unrecorded();
        text.draw_in(
            canvas,
            layout.content,
            Align::Left,
            hint,
            field.size,
            if look.enabled {
                field.hint
            } else {
                theme::role_text_disabled()
            },
        );
    }
    crate::field_input::paint_line(
        canvas,
        text,
        number.field(),
        layout.content,
        field.size,
        focused,
        if look.enabled { field.ink } else { field.hint },
        field.selection,
        field.caret,
    );
    if !layout.unit.is_empty() && !number.field().is_empty() {
        text.draw_in(
            canvas,
            layout.unit,
            Align::Left,
            number.format().unit,
            field.size,
            if look.enabled {
                style.unit
            } else {
                theme::role_text_disabled()
            },
        );
    }
    let divider = Rect::new(
        layout.up.x - field.edge_width.max(1),
        layout.up.y,
        field.edge_width.max(1),
        layout.down.bottom() - layout.up.y,
    );
    // Leave a pixel of field between the divider and the outline, even
    // when the arrow lights up. The two hit boxes stay where they were.
    let separate = field.edge_width == 1
        && field.sunken.is_none()
        && controls::emphasize_focus(field.edge, field.focused_edge);
    let inside = layout.frame.inset(2 + i32::from(focused));
    canvas.fill(
        if separate {
            divider.intersect(inside)
        } else {
            divider
        },
        field.edge,
    );
    for (part, area, mark) in [
        (Part::Up, layout.up, ICON_ASCENDING),
        (Part::Down, layout.down, ICON_DESCENDING),
    ] {
        let draw = |canvas: &mut Canvas| {
            controls::quiet_button(
                canvas,
                area,
                &style.arrow,
                look.arrow(part, number),
                |canvas, inside, ink| {
                    text.draw_in(canvas, inside, Align::Centre, mark, field.size, ink);
                },
            )
        };
        if separate {
            canvas.clipped(inside, draw);
        } else {
            draw(canvas);
        }
    }
}

#[must_use]
pub fn interaction(enabled: bool, focused: Option<bool>) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused,
        checked: None,
        selected: None,
        expanded: None,
    }
}

#[must_use]
pub fn arrow_interaction(
    number: &NumberField,
    part: Part,
    enabled: bool,
) -> WidgetInteractionState {
    let usable = enabled && number.can_step(part);
    WidgetInteractionState {
        interactive: true,
        enabled: usable,
        supports_press: usable,
        focused: None,
        checked: None,
        selected: None,
        expanded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn percent(value: f64) -> NumberField {
        NumberField::new(
            value,
            Range::new(0.0, 100.0).stepped(1.0),
            Steps {
                fine: 1.0,
                coarse: 10.0,
            },
            Format::whole().with_unit("%"),
        )
    }

    fn seconds(value: f64) -> NumberField {
        NumberField::new(
            value,
            Range::new(0.0, 60.0),
            Steps {
                fine: 0.1,
                coarse: 1.0,
            },
            Format::decimals(2).with_unit("s"),
        )
    }

    #[test]
    fn a_number_is_written_with_its_decimals_and_the_regions_mark() {
        assert_eq!(Format::whole().write(41.6), "42");
        assert_eq!(Format::decimals(2).write(1.5), "1.50");
        assert_eq!(Format::decimals(2).with_mark(',').write(1.5), "1,50");
        assert_eq!(Format::decimals(1).write(-0.04), "0.0", "never minus zero");
        assert_eq!(Format::decimals(1).write(-2.25), "-2.3");
        assert_eq!(Format::whole().with_unit("px").write(12.0), "12");
    }

    #[test]
    fn personal_decimal_changes_keep_the_number_and_explicit_overrides() {
        use crate::regional::{self, Preferences, Region};
        let mut number = seconds(2.5);
        for (region, shown, ungrouped) in [
            (Region::Germany, "2,50", "1234,50"),
            (Region::UnitedStates, "2.50", "1234.50"),
        ] {
            regional::with_preferences(
                &Preferences {
                    region: Some(region),
                    ..Preferences::default()
                },
                || {
                    assert!(!number.commit(), "formatting retains the numeric value");
                    assert_eq!(number.text(), shown);
                    assert_eq!(number.value(), 2.5);
                    assert_eq!(number.typed(), Some(2.5));
                    assert_eq!(number.format().with_mark('.').write(2.5), "2.50");
                    assert_eq!(number.format().with_mark(',').write(2.5), "2,50");
                    assert_eq!(
                        Format::decimals(2).write(1234.5),
                        ungrouped,
                        "editable numbers stay ungrouped"
                    );
                },
            );
        }
    }

    #[test]
    fn a_number_is_read_with_either_mark_a_sign_and_its_unit() {
        let format = Format::decimals(2).with_mark(',').with_unit("px");
        assert_eq!(format.read("1,5"), Some(1.5));
        assert_eq!(format.read("1.5"), Some(1.5), "the mark the keyboard has");
        assert_eq!(format.read("  -3 "), Some(-3.0));
        assert_eq!(format.read("\u{2212}3"), Some(-3.0));
        assert_eq!(format.read("+ 4"), Some(4.0));
        assert_eq!(format.read("12px"), Some(12.0));
        assert_eq!(format.read("12 px"), Some(12.0));
        assert_eq!(format.read(",5"), Some(0.5));
        assert_eq!(format.read("5,"), Some(5.0));
        for nothing in [
            "", " ", "-", ",", "1,000.5", "1.2.3", "12em", "abc", "1e9", "px",
        ] {
            assert_eq!(format.read(nothing), None, "{nothing:?}");
        }
    }

    #[test]
    fn a_value_is_kept_inside_its_limits_on_its_step() {
        let mut number = percent(140.0);
        assert_eq!(number.value(), 100.0);
        assert_eq!(number.text(), "100");
        assert!(number.set_value(42.4));
        assert_eq!((number.value(), number.text()), (42.0, "42"));
        assert!(!number.set_value(41.8), "settles onto the same step");
        assert!(number.set_range(Range::new(0.0, 30.0).stepped(1.0)));
        assert_eq!(number.value(), 30.0);
        let second = seconds(1.234);
        assert_eq!((second.value(), second.text()), (1.23, "1.23"));
    }

    #[test]
    fn what_is_typed_becomes_the_value_only_when_committed() {
        let mut number = percent(50.0);
        number.field_mut().select_all();
        number.field_mut().insert("73");
        assert_eq!(number.value(), 50.0, "typing alone changes nothing");
        assert_eq!(number.typed(), Some(73.0));
        assert!(number.commit());
        assert_eq!((number.value(), number.text()), (73.0, "73"));
        number.field_mut().select_all();
        number.field_mut().insert("250 %");
        assert_eq!(number.typed(), Some(100.0), "settled as it would be taken");
        assert!(number.commit());
        assert_eq!(number.text(), "100");
        number.field_mut().select_all();
        number.field_mut().insert("lots");
        assert!(!number.is_valid());
        assert!(
            !number.commit(),
            "typing that is not a number changes nothing"
        );
        assert_eq!(number.text(), "100", "and gives the last value back");
    }

    #[test]
    fn escape_gives_the_value_back_and_says_whether_it_changed_anything() {
        let mut number = percent(20.0);
        assert!(!number.revert(), "nothing typed: Escape is the window's");
        number.field_mut().insert("5");
        assert_eq!(number.text(), "205");
        assert!(number.revert());
        assert_eq!((number.value(), number.text()), (20.0, "20"));
    }

    #[test]
    fn the_arrow_keys_and_page_keys_step_from_what_is_typed() {
        let mut number = percent(50.0);
        assert_eq!(number.key(Key::Up), Some(true));
        assert_eq!(number.value(), 51.0);
        assert_eq!(number.key(Key::PageDown), Some(true));
        assert_eq!(number.value(), 41.0);
        number.field_mut().select_all();
        number.field_mut().insert("7");
        assert_eq!(number.key(Key::Up), Some(true));
        assert_eq!((number.value(), number.text()), (8.0, "8"));
        number.field_mut().select_all();
        number.field_mut().insert("x");
        assert_eq!(number.key(Key::Down), Some(true), "from the value");
        assert_eq!(number.value(), 7.0);
        assert_eq!(number.key(Key::PageUp), Some(true));
        for key in [
            Key::Left,
            Key::Right,
            Key::Home,
            Key::End,
            Key::Enter,
            Key::Escape,
        ] {
            assert_eq!(
                number.key(key),
                None,
                "{key:?} is the field's or the window's"
            );
        }
        assert!(number.set_value(100.0));
        assert_eq!(number.key(Key::Up), Some(false), "stops at the top");
        assert!(!number.can_step(Part::Up));
        assert!(number.can_step(Part::Down));
    }

    #[test]
    fn the_wheel_and_the_arrows_step_by_the_fine_step() {
        let mut number = seconds(1.0);
        assert!(number.wheel(-2), "turned away raises");
        assert_eq!(number.value(), 1.2);
        assert!(number.wheel(1));
        assert_eq!((number.value(), number.text()), (1.1, "1.10"));
        assert!(number.press(Part::Down));
        assert_eq!(number.value(), 1.0);
        assert!(number.press(Part::Up));
        assert!(!number.press(Part::Text));
        assert_eq!(number.value(), 1.1);
    }

    #[test]
    fn a_new_mark_rewrites_the_number_in_place() {
        let mut number = seconds(2.5);
        assert_eq!(number.text(), "2.50");
        assert!(!number.set_format(number.format().with_mark(',')));
        assert_eq!(number.text(), "2,50");
        number.field_mut().select_all();
        number.field_mut().insert("3.75");
        assert!(number.commit());
        assert_eq!(number.text(), "3,75");
        let whole = NumberField::whole(5, -3, 9);
        assert_eq!((whole.value(), whole.text()), (5.0, "5"));
        assert_eq!(whole.range(), Range::new(-3.0, 9.0).stepped(1.0));
    }

    const WIDTH: i32 = 200;
    const HEIGHT: i32 = 40;

    fn painted(number: &NumberField, look: Look) -> (crate::test_harness::TestFrame, Layout) {
        let style = NumberStyle::standard();
        let mut layout = None;
        let frame = crate::test_harness::TestFrame::paint_text(
            WIDTH,
            HEIGHT,
            Some(theme::role_chrome()),
            |canvas, text| {
                let placed = Layout::new(Rect::new(10, 8, 120, 26), text, &number.format(), &style);
                paint(canvas, text, &placed, number, look, &style);
                layout = Some(placed);
            },
        )
        .keep();
        (frame, layout.unwrap())
    }

    #[test]
    fn a_trimmed_format_leaves_off_the_zeros_at_the_end() {
        let format = Format::decimals(6).trimmed();
        assert_eq!(format.write(1.5), "1.5");
        assert_eq!(format.write(2.0), "2");
        assert_eq!(format.write(0.000_001_4), "0.000001");
        assert_eq!(format.with_mark(',').write(72.25), "72,25");
        assert_eq!(
            Format::whole().trimmed().write(100.0),
            "100",
            "a whole number keeps its zeros"
        );
    }

    #[test]
    fn signed_and_decimal_pastes_keep_their_meaning_and_report_adjustment() {
        for (input, value, note) in [
            ("-640", 1.0, true),
            ("−640", 1.0, true),
            ("+640", 640.0, false),
            ("1024.0", 1024.0, false),
            ("1024,0", 1024.0, false),
            ("1,024", 1.0, true),
        ] {
            let mut number = NumberField::whole(640, 1, 8192);
            number.field_mut().select_all();
            number.insert(input);
            assert_eq!(number.text(), input);
            assert_eq!(number.typed(), Some(value));
            assert_eq!(number.adjustment_note().is_some(), note);
            number.commit();
            assert_eq!(number.value(), value);
            assert_eq!(number.adjustment_note().is_some(), note);
            if note {
                assert_eq!(
                    number.adjustment_note().unwrap(),
                    format!(
                        "Changed to {}, the nearest value allowed here.",
                        number.text()
                    )
                );
            }
            number.insert(".");
            assert!(number.adjustment_note().is_none());
        }
        let mut number = NumberField::whole(640, 1, 8192);
        number.field_mut().select_all();
        number.insert("1.2.3");
        assert!(number.is_wrong());
        number.commit();
        assert_eq!(number.value(), 640.0);
        number.field_mut().select_all();
        number.insert("-640");
        assert!(number.field_mut().undo());
        assert_eq!(number.text(), "640");
    }

    #[test]
    fn only_what_a_number_can_hold_is_typed() {
        let mut size = NumberField::whole(640, 1, 8192);
        size.field_mut().select_all();
        assert!(size.insert(" 0 px"));
        assert_eq!(size.text(), " 0 ");
        assert!(size.insert("-.,"));
        assert!(size.is_wrong());
        let mut offset = NumberField::new(
            0.0,
            Range::new(-1.0, 1.0),
            Steps {
                fine: 0.1,
                coarse: 0.5,
            },
            Format::decimals(2).with_mark(','),
        );
        offset.field_mut().select_all();
        assert!(offset.insert("-0,5x"));
        assert_eq!(offset.text(), "-0,5");
        assert_eq!(offset.typed(), Some(-0.5));
    }

    #[test]
    fn a_blank_field_waits_for_a_number_and_steps_from_its_value() {
        let mut figure = NumberField::new(
            72.0,
            Range::new(-f64::MAX, f64::MAX),
            Steps {
                fine: 1.0,
                coarse: 10.0,
            },
            Format::decimals(6).trimmed(),
        )
        .blank();
        assert!(figure.is_empty() && !figure.is_wrong());
        assert_eq!(figure.typed(), None);
        assert!(!figure.commit(), "Enter leaves it empty");
        assert_eq!(figure.text(), "");
        assert!(!figure.revert());
        assert_eq!(figure.key(Key::Up), Some(true), "steps from the value");
        assert_eq!((figure.value(), figure.text()), (73.0, "73"));
        assert!(figure.clear());
        figure.insert("7a");
        assert_eq!(figure.text(), "7");
        figure.field_mut().insert("x");
        assert!(figure.is_wrong());
        assert!(!figure.commit());
        assert_eq!(
            figure.text(),
            "73",
            "typing that is not a number is given the value back"
        );
        let mut whole = NumberField::whole(3, 0, 9);
        assert!(!whole.clear(), "a field that must hold a number keeps it");
        assert_eq!(whole.text(), "3");
    }

    #[test]
    fn an_arrow_steps_from_what_is_typed_and_a_field_can_hold_more() {
        let mut number = percent(100.0);
        assert!(!number.can_step(Part::Up));
        number.field_mut().select_all();
        number.insert("40");
        assert!(number.can_step(Part::Up), "from what is typed");
        let long = NumberField::whole(1, 0, 9).with_limit(4);
        assert_eq!(long.text(), "1", "the value is kept");
        let mut long = long;
        long.field_mut().insert("23456");
        assert_eq!(long.text(), "1234");
    }

    #[test]
    fn a_wrong_number_in_a_sunken_box_wears_the_failure_edge_at_rest() {
        let text = Text::new().expect("the compiled-in font");
        let style = NumberStyle::standard().with_field(FieldStyle {
            sunken: Some(controls::Bevel {
                thickness: 2,
                light: theme::role_bevel_light(),
                shadow: theme::role_bevel_shadow(),
            }),
            hint_with_keys: true,
            ..FieldStyle::standard()
        });
        let mut number = percent(5.0);
        number.field_mut().insert("x");
        let layout = Layout::new(Rect::new(10, 8, 120, 26), &text, &number.format(), &style);
        let bytes = crate::test_harness::TestFrame::paint(
            WIDTH,
            HEIGHT,
            Some(theme::role_chrome()),
            |canvas| paint(canvas, &text, &layout, &number, Look::enabled(), &style),
        )
        .keep();
        assert_eq!(
            bytes.pixel(layout.frame.centre_x(), layout.frame.y),
            style.invalid_edge
        );
        let blank = percent(5.0).blank();
        let bytes = crate::test_harness::TestFrame::paint(
            WIDTH,
            HEIGHT,
            Some(theme::role_chrome()),
            |canvas| {
                let focused = Look {
                    focused: true,
                    ..Look::enabled()
                };
                paint_hinted(canvas, &text, &layout, &blank, focused, "was 5", &style);
            },
        );
        assert!(
            bytes.drawn_in(layout.content, style.field.hint, style.field.face),
            "a style that keeps its hint with the keys keeps it here too"
        );
    }

    #[test]
    fn an_empty_field_shows_its_hint_and_no_unit() {
        let number = percent(5.0).blank();
        let text = Text::new().expect("the compiled-in font");
        let style = NumberStyle::standard();
        let layout = Layout::new(Rect::new(10, 8, 120, 26), &text, &number.format(), &style);
        let bytes = crate::test_harness::TestFrame::paint(
            WIDTH,
            HEIGHT,
            Some(theme::role_chrome()),
            |canvas| {
                paint_hinted(
                    canvas,
                    &text,
                    &layout,
                    &number,
                    Look::enabled(),
                    "was 5",
                    &style,
                );
            },
        )
        .keep();
        assert!(bytes.holds(layout.content, style.field.hint), "the hint");
        assert!(
            !bytes.holds(layout.unit, style.unit),
            "no unit after nothing"
        );
        assert_eq!(
            bytes.pixel(layout.frame.centre_x(), layout.frame.y),
            style.field.edge,
            "empty is not wrong"
        );
    }

    #[test]
    fn the_arrows_stand_at_the_end_after_the_number_and_its_unit() {
        let (bytes, layout) = painted(&percent(50.0), Look::enabled());
        assert_eq!(layout.up.right(), layout.frame.right() - 1);
        assert_eq!(layout.up.x, layout.down.x);
        assert_eq!(layout.up.bottom(), layout.down.y);
        assert!(layout.content.right() <= layout.unit.x);
        assert!(layout.unit.right() <= layout.up.x);
        let style = NumberStyle::standard();
        assert!(bytes.holds(layout.content, style.field.ink), "the number");
        assert!(
            bytes.drawn_in(layout.unit, style.unit, style.field.face),
            "its unit"
        );
        assert!(
            bytes.holds(layout.up, style.arrow.label)
                || bytes.holds(layout.up, theme::role_text_muted())
        );
        assert_eq!(
            bytes.pixel(layout.frame.centre_x(), layout.frame.y),
            style.field.edge
        );
        let centre = |area: Rect| (f64::from(area.centre_x()), f64::from(area.centre_y()));
        let (x, y) = centre(layout.up);
        assert_eq!(layout.hit(x, y), Some(Part::Up));
        let (x, y) = centre(layout.down);
        assert_eq!(layout.hit(x, y), Some(Part::Down));
        let (x, y) = centre(layout.content);
        assert_eq!(layout.hit(x, y), Some(Part::Text));
        assert_eq!(layout.hit(2.0, 2.0), None);
        let plain = Layout::new(
            Rect::new(0, 0, 100, 24),
            &Text::new().expect("the compiled-in font"),
            &Format::whole(),
            &style,
        );
        assert!(plain.unit.is_empty());
    }

    #[test]
    fn an_arrow_lights_under_the_pointer_and_dims_at_the_limit() {
        let look = Look {
            hovered: Some(Part::Down),
            ..Look::enabled()
        };
        let (bytes, layout) = painted(&percent(100.0), look);
        let style = NumberStyle::standard();
        assert!(
            bytes.holds(layout.down, style.arrow.palette.face(ButtonState::Hovered)),
            "the arrow under the pointer shows its face"
        );
        assert!(
            bytes.holds(layout.up, style.arrow.label_disabled),
            "the arrow that can step no further is dimmed"
        );
        assert_eq!(look.arrow(Part::Up, &percent(100.0)), ButtonState::Disabled);
        assert_eq!(
            look.arrow(Part::Down, &percent(100.0)),
            ButtonState::Hovered
        );
    }

    #[test]
    fn the_edge_says_when_what_is_typed_is_not_a_number_or_it_has_the_keys() {
        let style = NumberStyle::standard();
        let mut number = percent(5.0);
        let focused = Look {
            focused: true,
            ..Look::enabled()
        };
        let (bytes, layout) = painted(&number, focused);
        assert_eq!(
            bytes.pixel(layout.frame.centre_x(), layout.frame.y),
            style.field.focused_edge
        );
        number.field_mut().insert("x");
        let (bytes, layout) = painted(&number, focused);
        assert_eq!(
            bytes.pixel(layout.frame.centre_x(), layout.frame.y),
            style.invalid_edge
        );
        let (bytes, layout) = painted(&percent(5.0), Look::default());
        assert_eq!(
            bytes.pixel(layout.content.right() - 2, layout.frame.bottom() - 3),
            theme::role_button_disabled(),
            "a field nobody can use wears the switched-off face"
        );
    }

    #[test]
    fn an_inventory_says_what_is_typed_and_which_arrows_can_be_pressed() {
        let number = percent(0.0);
        assert_eq!(
            number.inventory_value(),
            Some(WidgetValue::text(
                "0",
                Some(crate::widget::WidgetTextSelection {
                    anchor: 1,
                    cursor: 1
                })
            ))
        );
        let field = interaction(true, Some(true));
        assert!(field.interactive && field.enabled && field.supports_press);
        assert_eq!(field.focused, Some(true));
        assert!(!arrow_interaction(&number, Part::Down, true).enabled);
        assert!(arrow_interaction(&number, Part::Up, true).supports_press);
        assert!(!arrow_interaction(&number, Part::Up, false).enabled);
    }
}
