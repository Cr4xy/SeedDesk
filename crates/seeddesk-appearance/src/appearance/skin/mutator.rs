//! Mutator-specific skin overrides for `check_box` and `switch` (dispatched for `Family::Mutator`);
//! all other Mutator controls use the shared standard painters.

use super::super::theme::Theme;
use super::controls::face;
use super::{Area, Corner, Corners, Icon, Look, Painter, Part, Shaped, State};

pub const SWITCH_KNOB_INSET: i32 = 4;

/// Every corner the way `theme` draws one reaching `radius` logical pixels,
/// as written: the Mutator scales a corner with the person's text size only
/// where it draws it, and the knob's is measured from the knob.
fn corners(theme: &Theme, radius: i32) -> Corners {
    if radius <= 0 {
        return Corners::SQUARE;
    }
    Corners::all(Corner::themed(&theme.shape, radius as f32))
}

/// Mutator check box: draws face and, when `state.selected`, a full-box check mark in `look.mark`;
/// callers rendering a text glyph leave `look.mark` transparent and draw it themselves.
pub(super) fn check_box(painter: &mut dyn Painter, area: Area, look: &Look, state: State) {
    face(painter, area, look, state);
    if state.selected {
        painter.part(Part::Mark);
        painter.icon(area, Icon::Check, look.mark);
    }
}

pub(super) fn switch(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    face(painter, area, look, state);
    let side = (area.height - SWITCH_KNOB_INSET * 2).max(0);
    let x = if state.selected {
        area.right() - SWITCH_KNOB_INSET - side
    } else if state.mixed {
        area.x + (area.width - side) / 2
    } else {
        area.x + SWITCH_KNOB_INSET
    };
    let knob = Area::new(x, area.y + SWITCH_KNOB_INSET, side, side);
    // The Mutator has always laid its knob down as an area.
    painter.part(Part::Ground);
    painter.shaped(&Shaped {
        corners: corners(theme, side / 2),
        ..Shaped::plain(knob, look.mark)
    });
}
