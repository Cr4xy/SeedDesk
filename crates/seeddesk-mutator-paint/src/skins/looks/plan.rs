//! The looks of plan (`theme::mutator::plan`).

use super::{color, corners, mutator, plate, role};
use crate::Color;
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

fn card_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.plan.card)
}

pub fn card(fill: Color) -> Look {
    plate(fill, card_radius())
}

pub fn header() -> Look {
    mutator()
        .hover(role(|palette| palette.plan.header_hover))
        .corners(corners(card_radius()))
}

pub fn progress(done: Color) -> Look {
    mutator()
        .rest(role(|palette| palette.plan.track))
        .mark(color(done))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.plan.progress_bar
        })))
}
