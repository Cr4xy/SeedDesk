//! The looks of test jobs (`theme::mutator::test_jobs`).

use super::{color, corners, mutator, role};
use crate::Color;
use seeddesk_ui::appearance::metric;
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

pub fn tab() -> Look {
    mutator()
        .rest(role(|palette| palette.test_jobs.raised))
        .selected(role(|palette| palette.test_jobs.active_tab))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.test_jobs.tab
        })))
}

pub fn tile() -> Look {
    mutator()
        .rest(role(|palette| palette.test_jobs.surface))
        .corners(corners(metric(theme::with(|theme| {
            theme.shape.mutator.test_jobs.tile
        }))))
}

pub fn stat() -> Look {
    mutator()
        .rest(role(|palette| palette.test_jobs.raised))
        .corners(corners(metric(theme::with(|theme| {
            theme.shape.mutator.test_jobs.tile
        }))))
}

pub fn card() -> Look {
    mutator()
        .rest(role(|palette| palette.test_jobs.surface))
        .corners(corners(metric(theme::with(|theme| {
            theme.shape.mutator.test_jobs.card
        }))))
}

pub fn chip() -> Look {
    mutator()
        .rest(role(|palette| palette.test_jobs.raised))
        .corners(corners(metric(theme::with(|theme| {
            theme.shape.mutator.test_jobs.chip
        }))))
}

pub fn meter(fill: Color, height: i32) -> Look {
    mutator()
        .rest(role(|palette| palette.test_jobs.track))
        .mark(color(fill))
        .corners(corners(height / 2))
}
