//! Bridges drawing types to seeddesk_ui::appearance::skin: controls keep layout/hit-testing and
//! delegate rendering via Look, State, and Look::house fallback.

use seeddesk_ui::appearance::skin::{self, Area, Corner, Corners, Family, Look, State, BEVELLED};
use seeddesk_ui::appearance::theme::{self, Color, CornerStyle, Theme};
use seeddesk_ui::ButtonState;

use crate::bevel::Bevel;
use crate::canvas::Canvas;
use crate::geom::Rect;

#[must_use]
pub const fn area(rect: Rect) -> Area {
    Area::new(rect.x, rect.y, rect.width, rect.height)
}

#[must_use]
pub const fn rect(area: Area) -> Rect {
    Rect::new(area.x, area.y, area.width, area.height)
}

#[must_use]
pub const fn colour(argb: u32) -> Color {
    Color::from_argb(argb)
}

/// Every corner reaching `radius` logical pixels as the theme draws its
/// corners: rounded off under Original, cut or square under a theme that
/// says so ([`Corner::themed`]).
#[must_use]
pub fn rounded(radius: i32) -> Corners {
    let size = radius.max(0) as f32;
    theme::with(|theme| {
        Corners::all(match theme.shape.corners {
            CornerStyle::Round => Corner::Round(size),
            CornerStyle::Cut | CornerStyle::Scoop | CornerStyle::Square => {
                Corner::themed(&theme.shape, size)
            }
        })
    })
}

#[must_use]
pub const fn state(state: ButtonState) -> State {
    match state {
        ButtonState::Idle => State::REST,
        ButtonState::Hovered => State::REST.hovered(true),
        ButtonState::Pressed => State::REST.pressed(true),
        ButtonState::Disabled => State::REST.disabled(true),
    }
}

/// Whether an outline of this colour says its control has the keys. A shared style says so by
/// recolouring its outline alone, so its state is told the same way; under a theme whose outlines
/// wear the focus colour anyway they all count as focused, which is how they look.
#[must_use]
pub fn shows_focus(edge: u32) -> bool {
    edge == crate::theme::field_edge_focused()
}

#[must_use]
pub const fn bevel(bevel: Bevel) -> skin::Bevel {
    skin::Bevel {
        width: bevel.thickness as f32,
        light: colour(bevel.light),
        shade: colour(bevel.shadow),
    }
}

#[must_use]
pub const fn widget() -> Look {
    Look::new(Family::Widgets)
}

/// `look` drawn in the bevelled variant, on `with`, wherever the theme writes
/// no recipe for its kind: the house look of a window built out of bevels.
#[must_use]
pub const fn bevelled(look: Look, with: Bevel) -> Look {
    look.house(BEVELLED).bevel(bevel(with))
}

pub fn paint<T>(
    canvas: &mut Canvas,
    strength: f64,
    draw: impl FnOnce(&mut Canvas, &Theme) -> T,
) -> T {
    let theme = seeddesk_ui::appearance::theme::current();
    canvas.skin_faded(strength, |canvas| draw(canvas, &theme))
}
