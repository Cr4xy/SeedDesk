//! The plan card a chat keeps over its conversation.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanPalette {
    pub card: Color,
    pub header_hover: Color,
    /// Ordinary text on the plan card: titles, counts and open items.
    pub text: Color,
    /// Finished items, counts, plain notes and waiting marks.
    pub dim: Color,
    /// Item numbers and dropped items.
    pub faint: Color,
    /// The Plan label, fold chevron and section numbers.
    pub heading: Color,
    /// Done marks and the progress of an unfinished plan.
    pub done: Color,
    /// The track of a progress bar, behind its fill.
    pub track: Color,
}

impl PlanPalette {
    pub const ORIGINAL: Self = Self {
        card: Color::rgb(35, 41, 54),
        header_hover: Color::rgb(46, 55, 73),
        text: Color::rgb(229, 234, 244),
        dim: Color::rgb(150, 158, 176),
        faint: Color::rgb(135, 144, 162),
        heading: Color::rgb(156, 179, 213),
        done: Color::rgb(132, 214, 160),
        track: Color::rgb(62, 66, 82),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.header_hover = accent.recolor(self.header_hover, Role::ActiveControl);
    }
}

/// The text sizes of the plan card, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanTypography {
    /// The plan card's header: its label and count.
    pub heading: f32,
    /// The header's words and the section and item titles on the plan card.
    pub text: f32,
    /// Section counts, item numbers and notes on the plan card.
    pub detail: f32,
}

impl PlanTypography {
    pub const ORIGINAL: Self = Self {
        heading: 13.0,
        text: 12.5,
        detail: 11.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the plan
/// card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanShape {
    /// The corner of the plan card and its hovered header.
    pub card: i32,
    /// The corner of a progress bar and its fill.
    pub progress_bar: i32,
}

impl PlanShape {
    pub const ORIGINAL: Self = Self {
        card: 8,
        progress_bar: 2,
    };
}

/// The layout distances of the plan card, in logical pixels at the designed
/// text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PlanSpacing {
    pub header_height: i32,
    pub row_height: i32,
}

impl PlanSpacing {
    pub const ORIGINAL: Self = Self {
        header_height: 30,
        row_height: 21,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.plan.text", "mutator.plan.card"),
    Pair::text("mutator.plan.dim", "mutator.plan.card"),
    Pair::text("mutator.plan.faint", "mutator.plan.card"),
    Pair::text("mutator.plan.heading", "mutator.plan.card"),
    Pair::mark("mutator.plan.done", "mutator.plan.card"),
    Pair::text("mutator.plan.text", "mutator.plan.header_hover"),
    Pair::text("mutator.plan.heading", "mutator.plan.header_hover"),
    Pair::mark("mutator.plan.done", "mutator.plan.track"),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
