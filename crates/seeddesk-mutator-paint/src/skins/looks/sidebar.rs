//! The looks of sidebar (`theme::mutator::sidebar`).

use super::{color, corners, mutator, role};
use crate::Color;
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

fn button_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.sidebar.button)
}

pub fn new_chat(open: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if open {
                palette.sidebar.new_chat_open
            } else {
                palette.sidebar.new_chat
            }
        }))
        .corners(corners(button_radius()))
}

pub fn new_app(open: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if open {
                palette.sidebar.new_app_open
            } else {
                palette.sidebar.new_app
            }
        }))
        .corners(corners(button_radius()))
}

pub fn panel_button(open: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if open {
                palette.sidebar.panel_button_open
            } else {
                palette.sidebar.panel_button
            }
        }))
        .corners(corners(button_radius()))
}

pub fn pinned_row(open: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if open {
                palette.sidebar.row_selected
            } else {
                palette.sidebar.row_fill
            }
        }))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.sidebar.row
        })))
}

pub fn row_button() -> Look {
    mutator()
        .rest(role(|palette| palette.sidebar.row_button))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.sidebar.row_button
        })))
}

pub fn archive_filter(on: bool) -> Look {
    let (face, edge) = if on {
        (
            role(|palette| palette.sidebar.archive_filter_fill_on),
            role(|palette| palette.sidebar.archive_filter_edge_on),
        )
    } else {
        (
            role(|palette| palette.sidebar.archive_filter_fill),
            role(|palette| palette.sidebar.archive_filter_edge),
        )
    };
    mutator()
        .rest(face)
        .edge(1, edge)
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.sidebar.archive_filter
        })))
}

pub fn rename_field() -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.sidebar.rename_field
        })))
}

pub fn usage_meter(share: Color, radius: i32) -> Look {
    mutator()
        .rest(role(|palette| palette.sidebar.usage_track))
        .mark(color(share))
        .corners(corners(radius))
}

pub fn attention_sign(hover: Color) -> Look {
    mutator()
        .hover(color(hover))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.header.window_control
        })))
}
