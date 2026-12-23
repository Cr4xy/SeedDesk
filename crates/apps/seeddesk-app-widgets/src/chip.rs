//! Stateless pill chip widget: plain chips act, selectable ones toggle, and callers own labels and
//! selection state while this module handles layout (`flow`), hit-testing, keyboard actions
//! (`key`), and drawing (`ChipStyle::coloured` for semantic tags).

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

pub const ROLE: &str = "tag";

pub const REMOVE_ROLE: &str = "button";

const CROSS: &str = "\u{00d7}";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ChipStyle {
    pub plain: ButtonPalette,
    pub selected: ButtonPalette,
    pub edge: u32,
    pub selected_edge: u32,
    pub label: u32,
    pub selected_label: u32,
    pub label_disabled: u32,
    pub label_size: f32,
    pub padding: i32,
    pub remove_width: i32,
    /// Corner radius in pixels, or `None` for full pill ends (`height / 2`).
    pub radius: Option<i32>,
}

impl ChipStyle {
    #[must_use]
    pub fn standard() -> Self {
        Self {
            plain: ButtonPalette::new(
                theme::role_button_idle(),
                theme::button_pressed(),
                theme::role_button_disabled(),
            ),
            selected: ButtonPalette::new(
                theme::row_selected(),
                theme::button_primary_pressed(),
                theme::role_button_disabled(),
            ),
            edge: theme::role_button_edge(),
            selected_edge: theme::role_button_edge(),
            label: theme::role_text(),
            selected_label: theme::role_text_strong(),
            label_disabled: theme::role_text_muted(),
            label_size: theme::small_text_size(),
            padding: theme::button_padding(),
            remove_width: seeddesk_ui::appearance::metric(14),
            radius: None,
        }
    }

    /// Coloured chip applied to both plain and selected states: `face` at rest and disabled, `edge`
    /// for border and pressed fill, `ink` for text.
    #[must_use]
    pub fn coloured(face: u32, edge: u32, ink: u32) -> Self {
        let palette = ButtonPalette::new(face, edge, face);
        Self {
            plain: palette,
            selected: palette,
            edge,
            selected_edge: edge,
            label: ink,
            selected_label: ink,
            label_disabled: ink,
            ..Self::standard()
        }
    }

    #[must_use]
    pub fn focused(mut self, focused: bool) -> Self {
        if focused {
            self.edge = theme::field_edge_focused();
            self.selected_edge = self.edge;
        }
        self
    }

    #[must_use]
    pub fn scaled(self, scale: i32) -> Self {
        let scale = scale.max(1);
        Self {
            label_size: self.label_size * scale as f32,
            padding: self.padding * scale,
            remove_width: self.remove_width * scale,
            radius: self.radius.map(|radius| radius * scale),
            ..self
        }
    }

    #[must_use]
    pub fn ink(&self, selected: bool, state: ButtonState) -> u32 {
        if state == ButtonState::Disabled {
            self.label_disabled
        } else if selected {
            self.selected_label
        } else {
            self.label
        }
    }

    #[must_use]
    pub fn corner(&self, height: i32) -> i32 {
        self.radius.unwrap_or(height / 2)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chip<'a> {
    pub label: &'a str,
    pub selected: bool,
    pub removable: bool,
}

impl<'a> Chip<'a> {
    #[must_use]
    pub const fn new(label: &'a str) -> Self {
        Self {
            label,
            selected: false,
            removable: false,
        }
    }

    #[must_use]
    pub const fn selected(self, selected: bool) -> Self {
        Self { selected, ..self }
    }

    #[must_use]
    pub const fn removable(self) -> Self {
        Self {
            removable: true,
            ..self
        }
    }
}

#[must_use]
pub fn width(text: &Text, chip: &Chip<'_>, style: &ChipStyle) -> i32 {
    text.measure(chip.label, style.label_size)
        + style.padding * 2
        + if chip.removable {
            style.remove_width
        } else {
            0
        }
}

#[must_use]
pub fn parts(area: Rect, chip: &Chip<'_>, style: &ChipStyle) -> (Rect, Option<Rect>) {
    if chip.removable {
        let (body, cross) = area.split_right(style.remove_width.min(area.width.max(0)));
        (body.inset_xy(style.padding, 0), Some(cross))
    } else {
        (area.inset_xy(style.padding, 0), None)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Part {
    Chip,
    Remove,
}

#[must_use]
pub fn hit(area: Rect, chip: &Chip<'_>, style: &ChipStyle, x: f64, y: f64) -> Option<Part> {
    if !area.holds(x, y) {
        return None;
    }
    match parts(area, chip, style).1 {
        Some(cross) if cross.holds(x, y) => Some(Part::Remove),
        _ => Some(Part::Chip),
    }
}

/// Flows chips left-to-right in rows of `height` with `gap` spacing, wrapping at `area`'s right
/// edge. Oversized chips clamp to `area.width` on their own line; `area.height` is ignored so
/// callers clip lines themselves.
#[must_use]
pub fn flow(area: Rect, widths: impl IntoIterator<Item = i32>, height: i32, gap: i32) -> Vec<Rect> {
    let (left, right) = (area.x, area.right());
    let (mut x, mut y) = (left, area.y);
    widths
        .into_iter()
        .map(|width| {
            let width = width.clamp(0, area.width.max(0));
            if x > left && x + width > right {
                x = left;
                y += height + gap;
            }
            let placed = Rect::new(x, y, width, height);
            x += width + gap;
            placed
        })
        .collect()
}

pub fn chip(
    canvas: &mut Canvas,
    text: &Text,
    area: Rect,
    chip: &Chip<'_>,
    state: ButtonState,
    remove: ButtonState,
    style: &ChipStyle,
) {
    let _control = canvas.control_area(area);
    if area.is_empty() {
        return;
    }
    let (palette, edge) = if chip.selected {
        (style.selected, style.selected_edge)
    } else {
        (style.plain, style.edge)
    };
    let corner = style.corner(area.height);
    let face = |state| looks::colour(palette.face(state));
    let look = looks::widget()
        .rest(face(ButtonState::Idle))
        .hover(face(ButtonState::Hovered))
        .pressed(face(ButtonState::Pressed))
        .disabled(face(ButtonState::Disabled))
        .edge(1, looks::colour(edge))
        .corners(looks::rounded(corner));
    looks::paint(canvas, 1.0, |canvas, theme| {
        let state =
            looks::state(state).focused(state != ButtonState::Disabled && looks::shows_focus(edge));
        skin::button(canvas, theme, looks::area(area), &look, state);
    });
    let ink = style.ink(chip.selected, state);
    let (words, cross) = parts(area, chip, style);
    text.draw_in(
        canvas,
        words,
        Align::Centre,
        chip.label,
        style.label_size,
        ink,
    );
    if let Some(cross) = cross {
        if state != ButtonState::Disabled
            && matches!(remove, ButtonState::Hovered | ButtonState::Pressed)
        {
            let side = (area.height - 4).min(cross.width).max(0);
            let lit = Rect::new(
                cross.centre_x() - side / 2,
                area.centre_y() - side / 2,
                side,
                side,
            );
            let face = if remove == ButtonState::Pressed {
                palette.face(ButtonState::Pressed)
            } else {
                hover_tint_argb(palette.face(state))
            };
            let look = looks::widget()
                .rest(looks::colour(face))
                .corners(looks::rounded(side / 2));
            looks::paint(canvas, 1.0, |canvas, theme| {
                skin::button(canvas, theme, looks::area(lit), &look, skin::State::REST);
            });
        }
        text.draw_in(canvas, cross, Align::Centre, CROSS, style.label_size, ink);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Press,
    Remove,
}

#[must_use]
pub fn key(key: Key, typed: Option<&str>, chip: &Chip<'_>) -> Option<Action> {
    match key {
        Key::Enter => Some(Action::Press),
        Key::Character if typed == Some(" ") => Some(Action::Press),
        Key::Delete | Key::Backspace if chip.removable => Some(Action::Remove),
        _ => None,
    }
}

#[must_use]
pub fn interaction(
    chip: &Chip<'_>,
    selectable: bool,
    enabled: bool,
    focused: Option<bool>,
) -> WidgetInteractionState {
    WidgetInteractionState {
        interactive: true,
        enabled,
        supports_press: enabled,
        focused,
        checked: None,
        selected: selectable.then_some(chip.selected),
        expanded: None,
    }
}

#[must_use]
pub fn remove_label(label: &str) -> String {
    format!("Remove {label}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_harness::TestFrame;

    const WIDTH: i32 = 200;
    const HEIGHT: i32 = 40;

    fn painted(draw: impl FnOnce(&mut Canvas, &Text)) -> TestFrame {
        TestFrame::paint_text(WIDTH, HEIGHT, Some(theme::role_chrome()), draw).keep()
    }

    const PILL: Rect = Rect::new(10, 10, 120, 22);

    #[test]
    fn a_chip_is_a_pill_in_the_face_that_says_whether_it_is_selected() {
        let style = ChipStyle::standard();
        for selected in [false, true] {
            let tag = Chip::new("Drama").selected(selected);
            let bytes = painted(|canvas, text| {
                chip(
                    canvas,
                    text,
                    PILL,
                    &tag,
                    ButtonState::Idle,
                    ButtonState::Idle,
                    &style,
                );
            });
            let palette = if selected {
                style.selected
            } else {
                style.plain
            };
            assert_eq!(
                bytes.pixel(PILL.centre_x(), PILL.bottom() - 3),
                palette.face(ButtonState::Idle)
            );
            assert_eq!(bytes.pixel(PILL.centre_x(), PILL.y), style.edge);
            assert_eq!(
                bytes.pixel(PILL.x + 2, PILL.y + 2),
                theme::role_chrome(),
                "the end is round"
            );
            assert!(bytes.holds(
                PILL.inset_xy(style.padding, 0),
                style.ink(selected, ButtonState::Idle)
            ));
        }
        assert_eq!(style.corner(22), 11);
        assert_eq!(
            ChipStyle {
                radius: Some(4),
                ..style
            }
            .corner(22),
            4
        );
    }

    #[test]
    fn a_chip_answers_the_pointer_and_shows_when_it_cannot_be_pressed() {
        let style = ChipStyle::standard();
        let tag = Chip::new("Comedy");
        let bytes = painted(|canvas, text| {
            chip(
                canvas,
                text,
                PILL,
                &tag,
                ButtonState::Hovered,
                ButtonState::Idle,
                &style,
            );
        });
        assert_eq!(
            bytes.pixel(PILL.centre_x(), PILL.bottom() - 3),
            hover_tint_argb(theme::role_button_idle())
        );
        let bytes = painted(|canvas, text| {
            chip(
                canvas,
                text,
                PILL,
                &tag,
                ButtonState::Disabled,
                ButtonState::Idle,
                &style.focused(true),
            );
        });
        assert_eq!(
            bytes.pixel(PILL.centre_x(), PILL.bottom() - 3),
            theme::role_button_disabled()
        );
        assert!(bytes.drawn_in(PILL, style.label_disabled, theme::role_button_disabled()));
        assert_eq!(
            bytes.pixel(PILL.centre_x(), PILL.y),
            theme::field_edge_focused()
        );
    }

    #[test]
    fn the_cross_at_the_end_of_a_removable_chip_is_a_button_of_its_own() {
        let style = ChipStyle::standard();
        let tag = Chip::new("Horror").removable();
        let (words, cross) = parts(PILL, &tag, &style);
        let cross = cross.expect("a removable chip has a cross");
        assert_eq!(cross.right(), PILL.right());
        assert_eq!(cross.width, style.remove_width);
        assert!(words.right() <= cross.x);
        assert_eq!(
            hit(PILL, &tag, &style, f64::from(cross.centre_x()), 20.0),
            Some(Part::Remove)
        );
        assert_eq!(
            hit(PILL, &tag, &style, f64::from(PILL.x + 12), 20.0),
            Some(Part::Chip)
        );
        assert_eq!(hit(PILL, &tag, &style, 5.0, 20.0), None);
        assert_eq!(
            hit(
                PILL,
                &Chip::new("Horror"),
                &style,
                f64::from(cross.centre_x()),
                20.0
            ),
            Some(Part::Chip),
            "a chip that cannot be taken off has no cross to press"
        );
        let bytes = painted(|canvas, text| {
            chip(
                canvas,
                text,
                PILL,
                &tag,
                ButtonState::Hovered,
                ButtonState::Hovered,
                &style,
            );
        });
        assert!(
            bytes.drawn_in(
                cross,
                style.label,
                hover_tint_argb(hover_tint_argb(theme::role_button_idle()))
            ),
            "the cross is drawn"
        );
        assert!(
            bytes.holds(
                cross,
                hover_tint_argb(hover_tint_argb(theme::role_button_idle()))
            ),
            "the cross under the pointer stands on a face of its own"
        );
        let text = Text::new().expect("the compiled-in font");
        assert_eq!(
            width(&text, &tag, &style),
            width(&text, &Chip::new("Horror"), &style) + style.remove_width
        );
    }

    #[test]
    fn coloured_chips_keep_their_colours_whatever_their_state() {
        let style = ChipStyle::coloured(0xff2f5540, 0xff4f8a68, 0xffb6ecca);
        let tag = Chip::new("Wanted");
        let bytes = painted(|canvas, text| {
            chip(
                canvas,
                text,
                PILL,
                &tag,
                ButtonState::Idle,
                ButtonState::Idle,
                &style,
            );
        });
        assert_eq!(bytes.pixel(PILL.centre_x(), PILL.bottom() - 3), 0xff2f5540);
        assert_eq!(bytes.pixel(PILL.centre_x(), PILL.y), 0xff4f8a68);
        assert!(bytes.holds(PILL, 0xffb6ecca));
        assert_eq!(style.plain.face(ButtonState::Pressed), 0xff4f8a68);
        assert_eq!(style.ink(true, ButtonState::Disabled), 0xffb6ecca);
    }

    #[test]
    fn a_row_of_chips_wraps_where_the_next_would_pass_the_right_edge() {
        let area = Rect::new(10, 20, 100, 0);
        let placed = flow(area, [40, 40, 40, 150, 10], 18, 4);
        assert_eq!(placed[0], Rect::new(10, 20, 40, 18));
        assert_eq!(placed[1], Rect::new(54, 20, 40, 18));
        assert_eq!(placed[2], Rect::new(10, 42, 40, 18), "the third wraps");
        assert_eq!(
            placed[3],
            Rect::new(10, 64, 100, 18),
            "one wider than the area is cut down and stands alone"
        );
        assert_eq!(placed[4], Rect::new(10, 86, 10, 18));
        assert!(flow(area, [], 18, 4).is_empty());
        // The first chip never wraps, however wide.
        assert_eq!(flow(area, [500], 18, 4)[0].y, 20);
    }

    #[test]
    fn keys_press_a_chip_or_take_a_removable_one_off() {
        let plain = Chip::new("Drama");
        let removable = plain.removable();
        for chip in [plain, removable] {
            assert_eq!(key(Key::Enter, None, &chip), Some(Action::Press));
            assert_eq!(key(Key::Character, Some(" "), &chip), Some(Action::Press));
            assert_eq!(key(Key::Character, Some("x"), &chip), None);
            assert_eq!(key(Key::Escape, None, &chip), None);
        }
        assert_eq!(key(Key::Delete, None, &removable), Some(Action::Remove));
        assert_eq!(key(Key::Backspace, None, &removable), Some(Action::Remove));
        assert_eq!(key(Key::Delete, None, &plain), None);
        assert_eq!(key(Key::Backspace, None, &plain), None);
    }

    #[test]
    fn an_inventory_says_whether_a_selectable_chip_is_selected() {
        let on = Chip::new("Mine").selected(true);
        let state = interaction(&on, true, true, Some(false));
        assert!(state.interactive && state.enabled && state.supports_press);
        assert_eq!(state.selected, Some(true));
        assert_eq!(state.checked, None);
        let plain = interaction(&Chip::new("Drama"), false, false, None);
        assert_eq!(plain.selected, None);
        assert!(!plain.enabled && !plain.supports_press);
        assert_eq!(remove_label("Horror"), "Remove Horror");
    }
}
