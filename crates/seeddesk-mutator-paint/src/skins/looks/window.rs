//! The looks of window (`theme::mutator::window`).

use super::{corners, mutator, role};
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

fn pane_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.window.pane)
}

pub fn pane(wants_attention: bool, border: i32) -> Look {
    let edge = role(|palette| {
        if wants_attention {
            palette.window.pane_attention_border
        } else {
            palette.window.pane_border
        }
    });
    mutator()
        .rest(role(|palette| palette.window.pane_fill))
        .edge(border, edge)
        .corners(corners(pane_radius()))
}

pub fn pane_title(hovered: bool, border: i32) -> Look {
    mutator()
        .rest(role(|palette| {
            if hovered {
                palette.window.pane_title_hover
            } else {
                palette.window.pane_title_fill
            }
        }))
        .corners(corners(pane_radius() - border))
}
