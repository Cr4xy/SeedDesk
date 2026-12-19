//! The looks of search (`theme::mutator::search`).

use super::{corners, mutator, role};
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

pub fn field() -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .edge(1, role(|palette| palette.search.field_edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.search.field
        })))
}

pub fn button() -> Look {
    mutator()
        .rest(role(|palette| palette.button.plain))
        .hover(role(|palette| palette.transcript.find_button_hover))
        .selected(role(|palette| palette.search.selected_scope))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.search.button
        })))
}

pub fn timeline() -> Look {
    mutator()
        .rest(role(|palette| palette.search.timeline))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.search.timeline
        })))
}

pub fn result_card() -> Look {
    mutator()
        .rest(role(|palette| palette.search.card))
        .edge(1, role(|palette| palette.search.card_edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.search.card
        })))
}

pub fn quote() -> Look {
    mutator()
        .selected(role(|palette| palette.search.quote_highlight))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.search.quote_highlight
        })))
}
