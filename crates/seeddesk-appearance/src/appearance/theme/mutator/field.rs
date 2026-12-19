//! A text field a person types into, wherever it stands.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldPalette {
    pub caret: Color,
    pub fill: Color,
    pub text: Color,
    pub placeholder: Color,
}

impl FieldPalette {
    pub const ORIGINAL: Self = Self {
        caret: Color::rgb(153, 120, 255),
        fill: Color::rgb(20, 22, 28),
        text: Color::rgb(230, 232, 239),
        placeholder: Color::rgb(145, 150, 165),
    };

    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.caret = accent.recolor(self.caret, Role::Focus);
    }
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.field.text", "mutator.field.fill"),
    Pair::text("mutator.field.text", "mutator.window.selection"),
    Pair::text("mutator.field.placeholder", "mutator.field.fill"),
    Pair::mark("mutator.field.caret", "mutator.field.fill"),
    Pair::mark("mutator.field.caret", "mutator.transcript.message_field"),
    Pair::mark(
        "mutator.field.caret",
        "mutator.transcript.message_field_focused",
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
