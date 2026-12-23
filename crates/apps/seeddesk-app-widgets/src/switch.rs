//! Shared toggle switch for immediate-effect boolean settings (use check_box for deferred apply),
//! sharing check-box styling; callers own state and pass keys via key().

use seeddesk_app_ui::ButtonPalette;
use seeddesk_ui::{hover_tint_argb, ButtonState};

use seeddesk_ui::appearance::skin;

use crate::canvas::Canvas;
use crate::geom::Rect;
use crate::keys::Key;
use crate::looks;
use crate::text::{Align, Text};
use crate::theme;
use crate::widget::{WidgetInteractionState, WidgetSource};
use crate::widget_source;

pub const DRAW: WidgetSource = widget_source!(Draw);

pub const ROLE: &str = "switch";

const KNOB_INSET: i32 = skin::SWITCH_KNOB_INSET;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SwitchStyle {
    /// The track while the switch is off, and while it is on: at rest, held
    /// down, and unusable. Under the pointer a track takes the hover tint
    /// every button's face takes.
    pub off: ButtonPalette,
    pub on: ButtonPalette,
    pub edge: u32,
    pub hovered_edge: u32,
    pub knob: u32,
    pub knob_disabled: u32,
    pub label: u32,
    pub label_disabled: u32,
    pub label_size: f32,
}

impl SwitchStyle {
    /// The switch every window draws unless its look is its own: the faces
    /// and edges of the shared check box, so the two stand together in one
    /// form.
    #[must_use]
    pub fn standard() -> Self {
        Self {
            off: ButtonPalette::new(
                theme::role_field(),
                theme::button_pressed(),
                theme::role_button_disabled(),
            ),
            on: ButtonPalette::new(
                theme::button_primary(),
                theme::button_primary_pressed(),
                theme::role_button_disabled(),
            ),
            edge: theme::role_button_edge(),
            hovered_edge: hover_tint_argb(theme::role_button_edge()),
            knob: theme::role_text(),
            knob_disabled: theme::role_text_disabled(),
            label: theme::role_text(),
            label_disabled: theme::role_text_muted(),
            label_size: theme::text_size(),
        }
    }

    /// The same switch wearing the focus colour round its track while it has
    /// the keys, the way a text field and a check box do.
    #[must_use]
    pub fn focused(mut self, focused: bool) -> Self {
        if focused {
            self.edge = theme::field_edge_focused();
            self.hovered_edge = self.edge;
        }
        self
    }
}

/// How large the track of a switch standing in a row `height` tall is: as
/// tall as the shared check box in that row, and a little over twice as wide,
/// so the knob has somewhere to travel.
#[must_use]
pub fn track_size(height: i32) -> (i32, i32) {
    let tall = crate::controls::check_box_side(height);
    (tall * 2 + 4, tall)
}

#[must_use]
pub fn track_in(area: Rect) -> Rect {
    let (width, height) = track_size(area.height);
    Rect::new(
        area.x,
        area.centre_y() - height / 2,
        width.min(area.width.max(0)),
        height,
    )
}

#[must_use]
pub fn width(text: &Text, label: &str, height: i32) -> i32 {
    let words = if label.is_empty() {
        0
    } else {
        theme::role_gap() + text.measure(label, theme::text_size())
    };
    track_size(height).0 + words
}

pub fn switch(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    label: &str,
    on: bool,
    state: ButtonState,
    style: &SwitchStyle,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let track = track_in(area);
    track_alone(canvas, track, on, state, style);
    let words = Rect::new(
        track.right() + theme::role_gap(),
        area.y,
        (area.right() - track.right() - theme::role_gap()).max(0),
        area.height,
    );
    text.draw_in(
        canvas,
        words,
        Align::Left,
        label,
        style.label_size,
        if state == ButtonState::Disabled {
            style.label_disabled
        } else {
            style.label
        },
    );
}

/// The track and knob alone, filling `track`, for a row that lays its words
/// out itself — a name over a sentence saying what it does, say.
pub fn track_alone(
    canvas: &mut Canvas,
    track: Rect,
    on: bool,
    state: ButtonState,
    style: &SwitchStyle,
) {
    if track.is_empty() {
        return;
    }
    let palette = if on { style.on } else { style.off };
    let lit = matches!(state, ButtonState::Hovered | ButtonState::Pressed);
    let edge = if lit && state != ButtonState::Disabled {
        style.hovered_edge
    } else {
        style.edge
    };
    // SwitchStyle::focused gives both pointer states the same outline.
    let wide = state != ButtonState::Disabled
        && style.edge == style.hovered_edge
        && style.edge == theme::field_edge_focused()
        && crate::controls::emphasize_focus(theme::role_button_edge(), style.edge);
    let look = looks::widget()
        .rest(looks::colour(palette.face(state)))
        .edge(if wide { 2 } else { 1 }, looks::colour(edge))
        .mark(looks::colour(if state == ButtonState::Disabled {
            style.knob_disabled
        } else {
            style.knob
        }));
    looks::paint(canvas, 1.0, |canvas, theme| {
        skin::switch(
            canvas,
            theme,
            looks::area(track),
            &look,
            looks::state(state)
                .selected(on)
                .focused(state != ButtonState::Disabled && looks::shows_focus(edge)),
        );
    });
}

#[must_use]
pub fn knob(track: Rect, on: bool) -> Rect {
    let side = (track.height - KNOB_INSET * 2).max(1);
    let x = if on {
        track.right() - KNOB_INSET - side
    } else {
        track.x + KNOB_INSET
    };
    Rect::new(x, track.y + KNOB_INSET, side, side)
}

/// Maps a key press to the new switch state: Space/Enter toggle, Left/Home turn off, Right/End turn
/// on (returning the current state if already there), or None if unhandled.
#[must_use]
pub fn key(key: Key, typed: Option<&str>, on: bool) -> Option<bool> {
    match key {
        Key::Enter => Some(!on),
        Key::Character if typed == Some(" ") => Some(!on),
        Key::Left | Key::Home => Some(false),
        Key::Right | Key::End => Some(true),
        _ => None,
    }
}

/// The interaction facts an inventory states about one switch: it is pressed
/// like a button, and it says exactly whether it is on.
#[must_use]
pub fn interaction(on: bool, enabled: bool, focused: Option<bool>) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused,
        checked: Some(on),
        selected: None,
        expanded: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::TestFrame;

    fn painted(on: bool, state: ButtonState, style: &SwitchStyle) -> (TestFrame, Rect) {
        let track = track_in(Rect::new(10, 6, 100, 28));
        let frame = TestFrame::paint(120, 40, Some(theme::role_chrome()), |canvas| {
            track_alone(canvas, track, on, state, style);
        })
        .keep();
        (frame, track)
    }

    #[test]
    fn the_knob_and_the_face_say_whether_it_is_on() {
        let style = SwitchStyle::standard();
        for on in [false, true] {
            let (bytes, track) = painted(on, ButtonState::Idle, &style);
            let at = knob(track, on);
            assert_eq!(bytes.pixel(at.centre_x(), at.centre_y()), style.knob);
            let away = knob(track, !on);
            assert_eq!(
                bytes.pixel(away.centre_x(), away.centre_y()),
                if on { style.on } else { style.off }.face(ButtonState::Idle),
                "on = {on}"
            );
            assert!(at.x >= track.x && at.right() <= track.right());
        }
        assert!(knob(Rect::new(0, 0, 40, 18), true).x > knob(Rect::new(0, 0, 40, 18), false).x);
    }

    /// A switch nobody can move wears the switched-off face and a dim knob,
    /// whichever way it stands; one under the pointer takes the shared hover
    /// tint and a lit edge.
    #[test]
    fn a_switch_answers_the_pointer_and_shows_when_it_cannot_be_moved() {
        let style = SwitchStyle::standard();
        let (bytes, track) = painted(true, ButtonState::Disabled, &style);
        let knob_at = knob(track, true);
        assert_eq!(
            bytes.pixel(knob_at.centre_x(), knob_at.centre_y()),
            style.knob_disabled
        );
        let away = knob(track, false);
        assert_eq!(
            bytes.pixel(away.centre_x(), away.centre_y()),
            theme::role_button_disabled()
        );
        let (bytes, track) = painted(false, ButtonState::Hovered, &style);
        let away = knob(track, true);
        assert_eq!(
            bytes.pixel(away.centre_x(), away.centre_y()),
            hover_tint_argb(theme::role_field())
        );
        assert_eq!(bytes.pixel(track.centre_x(), track.y), style.hovered_edge);
        let focused = SwitchStyle::standard().focused(true);
        let (bytes, track) = painted(false, ButtonState::Idle, &focused);
        assert_eq!(
            bytes.pixel(track.centre_x(), track.y),
            theme::field_edge_focused()
        );
    }

    #[test]
    fn a_switch_stands_at_the_left_of_its_row_beside_its_words() {
        let text = Text::new().expect("the compiled-in font");
        let row = Rect::new(20, 10, 300, 28);
        let track = track_in(row);
        assert_eq!(track.x, row.x);
        assert_eq!(track.height, crate::controls::check_box_side(row.height));
        assert!(track.width > track.height * 2);
        assert_eq!(track.centre_y(), row.centre_y());
        assert_eq!(width(&text, "", row.height), track.width);
        assert!(
            width(&text, "Networking", row.height)
                > track.width + text.measure("Networking", theme::text_size())
        );
        assert!(track_in(Rect::new(0, 0, 10, 28)).width <= 10);
    }

    #[test]
    fn keys_turn_it_over_or_put_it_where_the_knob_is_sent() {
        for on in [false, true] {
            assert_eq!(key(Key::Enter, None, on), Some(!on));
            assert_eq!(key(Key::Character, Some(" "), on), Some(!on));
            assert_eq!(key(Key::Left, None, on), Some(false));
            assert_eq!(key(Key::Home, None, on), Some(false));
            assert_eq!(key(Key::Right, None, on), Some(true));
            assert_eq!(key(Key::End, None, on), Some(true));
            assert_eq!(key(Key::Character, Some("x"), on), None);
            assert_eq!(key(Key::Up, None, on), None);
            assert_eq!(key(Key::Escape, None, on), None);
        }
    }

    #[test]
    fn an_inventory_says_exactly_whether_a_switch_is_on() {
        let state = interaction(true, true, Some(false));
        assert!(state.interactive && state.enabled && state.supports_press);
        assert_eq!(state.checked, Some(true));
        assert_eq!(state.focused, Some(false));
        let off = interaction(false, false, None);
        assert_eq!(off.checked, Some(false));
        assert!(!off.enabled && !off.supports_press);
    }
}
