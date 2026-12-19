//! The looks of manager (`theme::mutator::manager`).

use super::{corners, mutator, plate, role};
use crate::Color;
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

fn card_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.manager.card)
}

fn button_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.manager.button)
}

pub fn event_row() -> Look {
    mutator()
        .rest(role(|palette| palette.manager.event_row))
        .hover(role(|palette| palette.manager.event_row_hover))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.manager.event_row
        })))
}

pub fn stop_card() -> Look {
    mutator()
        .rest(role(|palette| palette.manager.stop_card))
        .corners(corners(card_radius()))
}

pub fn stop() -> Look {
    mutator()
        .rest(role(|palette| palette.manager.stop))
        .corners(corners(button_radius()))
}

pub fn decision_card() -> Look {
    mutator()
        .rest(role(|palette| palette.manager.decision_card))
        .corners(corners(card_radius()))
}

pub fn decision(face: Color) -> Look {
    plate(face, button_radius())
}

pub fn back() -> Look {
    mutator()
        .rest(role(|palette| palette.button.plain))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.manager.back
        })))
}

pub fn reading_pane() -> Look {
    mutator()
        .rest(role(|palette| palette.manager.reading_pane))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.manager.reading_pane
        })))
}
