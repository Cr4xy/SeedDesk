//! The looks of the title bar across the content column, its buttons and
//! the window's own controls (`theme::mutator::header`).

use super::{corners, mutator, outlined, plate, role};
use crate::Color;
use seeddesk_ui::appearance::skin::{Icon, Look, State, TitleControl};
use seeddesk_ui::appearance::theme;

fn button_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.header.button)
}

pub fn strip() -> Look {
    mutator().rest(role(|palette| palette.header.fill))
}

pub fn button(face: Color) -> Look {
    plate(face, button_radius())
}

pub fn restart(face: Color) -> Look {
    plate(
        face,
        theme::with(|theme| theme.shape.mutator.header.restart),
    )
}

pub fn candidate_advisory() -> Look {
    mutator()
        .rest(role(|palette| palette.header.candidate_advisory))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.header.candidate_advisory
        })))
}

pub fn settings(open: bool) -> Look {
    let (edge, face) = if open {
        (
            role(|palette| palette.header.changes_open),
            role(|palette| palette.header.settings_open_fill),
        )
    } else {
        (
            role(|palette| palette.header.settings_border),
            role(|palette| palette.header.settings_fill),
        )
    };
    outlined(
        Color::from_theme(face),
        Color::from_theme(edge),
        1,
        button_radius(),
    )
}

pub fn window_control(
    area: seeddesk_ui::appearance::skin::Area,
    icon: Icon,
    hovered: bool,
) -> TitleControl {
    let hover = if icon == Icon::Close {
        role(|palette| palette.header.stop)
    } else {
        role(|palette| palette.header.window_control_hover)
    };
    TitleControl {
        area,
        icon,
        look: mutator()
            .hover(hover)
            .mark(role(|palette| palette.header.window_control_glyph))
            .corners(corners(theme::with(|theme| {
                theme.shape.mutator.header.window_control
            }))),
        state: State::REST.hovered(hovered),
    }
}
