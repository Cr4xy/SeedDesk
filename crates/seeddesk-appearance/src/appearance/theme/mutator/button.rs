//! The buttons every page and card shares: the main action and an ordinary
//! secondary one.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ButtonPalette {
    pub plain: Color,
    pub on_plain: Color,
    /// A control that cannot act now, wherever it stands.
    pub disabled: Color,
    pub on_disabled: Color,
    pub action: Color,
    pub on_action: Color,
}

impl ButtonPalette {
    pub const ORIGINAL: Self = Self {
        plain: Color::rgb(52, 58, 74),
        on_plain: Color::rgb(228, 231, 240),
        disabled: Color::rgb(61, 65, 76),
        on_disabled: Color::rgb(157, 162, 175),
        action: Color::rgb(74, 100, 188),
        on_action: Color::rgb(242, 243, 247),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.action = accent.recolor(self.action, Role::ActiveControl);
    }
}

pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    // An ordinary secondary button, at rest and, in the find bar, lit
    Pair::text("mutator.button.on_plain", "mutator.button.plain"),
    Pair::text(
        "mutator.button.on_plain",
        "mutator.transcript.find_button_hover",
    ),
    Pair::text("mutator.button.on_action", "mutator.button.action"),
    Pair::inactive("mutator.button.on_disabled", "mutator.button.disabled"),
];

pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
