//! The looks of questions (`theme::mutator::questions`).

use super::{corners, mutator, role};
use seeddesk_ui::appearance::skin::{Corners, Look};
use seeddesk_ui::appearance::theme;

fn button_corners() -> Corners {
    corners(theme::with(|theme| theme.shape.mutator.questions.button))
}

pub fn row() -> Look {
    mutator()
        .rest(role(|palette| palette.questions.row_fill))
        .hover(role(|palette| palette.questions.row_hover))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.questions.row
        })))
}

pub fn sheet() -> Look {
    mutator()
        .rest(role(|palette| palette.questions.sheet_fill))
        .edge(1, role(|palette| palette.questions.sheet_edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.questions.sheet
        })))
}

pub fn tab() -> Look {
    mutator()
        .rest(role(|palette| palette.questions.tab_fill))
        .hover(role(|palette| palette.questions.tab_hover))
        .selected(role(|palette| palette.questions.tab_current))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.questions.tab
        })))
}

pub fn close() -> Look {
    mutator()
        .hover(role(|palette| palette.questions.close_hover))
        .corners(button_corners())
}

/// One of the card's action buttons: the main one stands out even before it
/// can act, so it reads as waiting for an answer rather than as broken, and
/// either is quiet while it cannot act (`on` false).
pub fn button(primary: bool, on: bool) -> Look {
    mutator()
        .rest(role(|palette| match (primary, on) {
            (true, true) => palette.questions.primary,
            (true, false) => palette.questions.primary_inactive,
            (false, true) => palette.questions.secondary,
            (false, false) => palette.questions.secondary_inactive,
        }))
        .corners(button_corners())
}
