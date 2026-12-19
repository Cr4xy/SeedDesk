//! Every key is a typing shortcut with no evaluate "=" key because evaluation is live, freeing "="
//! for equations (e.g. x + 3 = 0).
//! Function keys insert paired brackets with the caret inside.

use crate::eval::Angle;
use crate::geom::Rect;
use crate::theme;
use seeddesk_app_drawing::widget::WidgetSource;
use seeddesk_app_drawing::widget_source;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Type(&'static str),
    /// Type both of these and leave the caret between them.
    Wrap(&'static str, &'static str),
    /// Take out the character before the caret, or the selection.
    Rub,
    Clear,
    /// Put the line and its answer into the list, and start a new one.
    Enter,
    Angle,
    /// Type the last answer.
    Answer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Digit,
    Operator,
    Name,
    Clear,
    Toggle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Key {
    pub label: &'static str,
    pub action: Action,
    pub tone: Tone,
}

const fn key(label: &'static str, action: Action, tone: Tone) -> Key {
    Key {
        label,
        action,
        tone,
    }
}

pub const COLUMNS: usize = 6;
pub const ROWS: usize = 6;

pub const KEY_DEFINITION: WidgetSource = widget_source!(Definition);

pub const KEYS: [Key; COLUMNS * ROWS] = [
    key("C", Action::Clear, Tone::Clear),
    key("\u{232b}", Action::Rub, Tone::Operator),
    key("(", Action::Wrap("(", ")"), Tone::Operator),
    key(")", Action::Type(")"), Tone::Operator),
    key(",", Action::Type(", "), Tone::Operator),
    key("x", Action::Type("x"), Tone::Name),
    key("sin", Action::Wrap("sin(", ")"), Tone::Operator),
    key("cos", Action::Wrap("cos(", ")"), Tone::Operator),
    key("tan", Action::Wrap("tan(", ")"), Tone::Operator),
    key("\u{221a}", Action::Wrap("\u{221a}(", ")"), Tone::Operator),
    key("^", Action::Type("^"), Tone::Operator),
    key("y", Action::Type("y"), Tone::Name),
    key("7", Action::Type("7"), Tone::Digit),
    key("8", Action::Type("8"), Tone::Digit),
    key("9", Action::Type("9"), Tone::Digit),
    key("\u{f7}", Action::Type("\u{f7}"), Tone::Operator),
    key("\u{3c0}", Action::Type("\u{3c0}"), Tone::Name),
    key("RAD", Action::Angle, Tone::Toggle),
    key("4", Action::Type("4"), Tone::Digit),
    key("5", Action::Type("5"), Tone::Digit),
    key("6", Action::Type("6"), Tone::Digit),
    key("\u{d7}", Action::Type("\u{d7}"), Tone::Operator),
    key("e", Action::Type("e"), Tone::Name),
    key("ANS", Action::Answer, Tone::Toggle),
    key("1", Action::Type("1"), Tone::Digit),
    key("2", Action::Type("2"), Tone::Digit),
    key("3", Action::Type("3"), Tone::Digit),
    key("\u{2212}", Action::Type("\u{2212}"), Tone::Operator),
    key("ln", Action::Wrap("ln(", ")"), Tone::Operator),
    key("!", Action::Type("!"), Tone::Operator),
    key("0", Action::Type("0"), Tone::Digit),
    key(".", Action::Type("."), Tone::Digit),
    key("=", Action::Type(" = "), Tone::Name),
    key("+", Action::Type("+"), Tone::Operator),
    key("log", Action::Wrap("log(", ")"), Tone::Operator),
    key("\u{21b5}", Action::Enter, Tone::Toggle),
];

/// One key's label, which for the angle key is the mode it would leave.
pub fn label(index: usize, angle: Angle) -> &'static str {
    match KEYS.get(index).map(|key| key.action) {
        Some(Action::Angle) => angle.label(),
        _ => KEYS.get(index).map_or("", |key| key.label),
    }
}

/// Keys scale to the full keypad rect rather than fixed size so narrow windows keep all columns.
/// Pixel rounding is distributed across the row/column so gaps never differ by more than 1px.
pub fn area_of(keypad: Rect, index: usize) -> Rect {
    if index >= KEYS.len() || keypad.is_empty() {
        return Rect::EMPTY;
    }
    let column = i32::try_from(index % COLUMNS).unwrap_or(0);
    let row = i32::try_from(index / COLUMNS).unwrap_or(0);
    let across = i32::try_from(COLUMNS).unwrap_or(1);
    let down = i32::try_from(ROWS).unwrap_or(1);
    let step = |start: i32, whole: i32, at: i32, count: i32| -> (i32, i32) {
        let from = start + whole * at / count;
        let to = start + whole * (at + 1) / count;
        (from, to - from)
    };
    let (x, width) = step(keypad.x, keypad.width, column, across);
    let (y, height) = step(keypad.y, keypad.height, row, down);
    Rect::new(
        x,
        y,
        (width - theme::role_key_gap()).max(1),
        (height - theme::role_key_gap()).max(1),
    )
}

pub const KEY_HIT_TEST: WidgetSource = widget_source!(HitTest);

pub fn at(keypad: Rect, x: f64, y: f64) -> Option<usize> {
    (0..KEYS.len()).find(|index| area_of(keypad, *index).holds(x, y))
}

#[cfg(test)]
mod tests {
    use super::{area_of, at, label, Action, Tone, COLUMNS, KEYS, ROWS};
    use crate::eval::Angle;
    use crate::geom::Rect;
    use crate::test_support::{centre, key_index};

    const KEYPAD: Rect = Rect::new(10, 100, 360, 240);

    #[test]
    fn every_key_has_a_label_and_a_place() {
        assert_eq!(KEYS.len(), COLUMNS * ROWS);
        for (index, key) in KEYS.iter().enumerate() {
            assert!(!key.label.is_empty(), "key {index} has no label");
            let area = area_of(KEYPAD, index);
            assert!(!area.is_empty(), "key {index} has no room");
            assert!(
                area.x >= KEYPAD.x
                    && area.y >= KEYPAD.y
                    && area.right() <= KEYPAD.right()
                    && area.bottom() <= KEYPAD.bottom(),
                "key {index} left the keypad: {area:?}"
            );
        }
    }

    #[test]
    fn the_keys_are_laid_out_in_rows_that_do_not_overlap() {
        for index in 0..KEYS.len() {
            for other in 0..index {
                let one = area_of(KEYPAD, index);
                let two = area_of(KEYPAD, other);
                assert!(
                    one.intersect(two).is_empty(),
                    "keys {index} and {other} stand on each other"
                );
            }
        }
        assert!(area_of(KEYPAD, COLUMNS).y > area_of(KEYPAD, 0).y);
        assert_eq!(area_of(KEYPAD, COLUMNS).x, area_of(KEYPAD, 0).x);
        assert!(area_of(KEYPAD, 1).x > area_of(KEYPAD, 0).x);
    }

    #[test]
    fn a_press_lands_on_the_key_it_was_aimed_at() {
        for index in 0..KEYS.len() {
            let (x, y) = centre(area_of(KEYPAD, index));
            assert_eq!(at(KEYPAD, x, y), Some(index));
        }
        assert_eq!(at(KEYPAD, 0.0, 0.0), None, "and nothing outside them does");
        assert_eq!(at(Rect::EMPTY, 0.0, 0.0), None);
    }

    #[test]
    fn a_keypad_with_no_room_still_answers_rather_than_dividing_by_nothing() {
        for keypad in [Rect::EMPTY, Rect::new(0, 0, 3, 3), Rect::new(0, 0, 60, 40)] {
            for index in 0..KEYS.len() {
                let area = area_of(keypad, index);
                assert!(area.width >= 0 && area.height >= 0);
            }
        }
        assert_eq!(area_of(KEYPAD, KEYS.len()), Rect::EMPTY);
    }

    #[test]
    fn the_angle_key_shows_the_mode_it_is_in() {
        let index = key_index(Action::Angle);
        assert_eq!(label(index, Angle::Radians), "RAD");
        assert_eq!(label(index, Angle::Degrees), "DEG");
        assert_eq!(KEYS[index].tone, Tone::Toggle);
        assert_eq!(
            label(0, Angle::Radians),
            "C",
            "and every other key is itself"
        );
        assert_eq!(label(KEYS.len(), Angle::Radians), "");
    }

    #[test]
    fn the_keys_a_calculator_needs_are_all_here() {
        let has = |label: &str| KEYS.iter().any(|key| key.label == label);
        for digit in ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9", "."] {
            assert!(has(digit), "no {digit} key");
        }
        for operator in ["+", "\u{2212}", "\u{d7}", "\u{f7}", "^", "(", ")"] {
            assert!(has(operator), "no {operator} key");
        }
        assert!(has("x") && has("y"), "the two names that draw a plot");
        assert!(has("="), "and the one that asks a question");
        assert!(KEYS.iter().any(|key| key.action == Action::Enter));
        assert!(KEYS.iter().any(|key| key.action == Action::Answer));
        assert!(KEYS.iter().any(|key| key.action == Action::Clear));
        assert!(KEYS.iter().any(|key| key.action == Action::Rub));
    }

    #[test]
    fn a_function_key_types_both_halves_of_its_brackets() {
        for key in KEYS.iter().filter(|key| key.label == "sin") {
            assert_eq!(key.action, Action::Wrap("sin(", ")"));
        }
        let bracket = KEYS
            .iter()
            .find(|key| key.label == "(")
            .expect("a bracket key");
        assert_eq!(bracket.action, Action::Wrap("(", ")"));
    }
}
