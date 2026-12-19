//! The looks of flake hunt (`theme::mutator::flake_hunt`).

use super::{corners, mutator, role};
use seeddesk_ui::appearance::metric;
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

pub fn button(main: bool) -> Look {
    mutator()
        .rest(role(|palette| {
            if main {
                palette.button.action
            } else {
                palette.button.plain
            }
        }))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.flake_hunt.button
        })))
}

/// A summary tile at the head of the page, and the band behind a table's
/// column heads and every other table row.
pub fn band() -> Look {
    mutator()
        .rest(role(|palette| palette.flake_hunt.heading_band))
        .corners(corners(metric(theme::with(|theme| {
            theme.shape.mutator.flake_hunt.heading_band
        }))))
}
