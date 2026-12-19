//! The Flake hunt panel.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlakeHuntPalette {
    pub title: Color,
    pub chat_link_label: Color,
    /// The band behind the summary tiles, a table's column heads and every
    /// other row of a table.
    pub heading_band: Color,
    pub heading: Color,
    /// Ordinary text, and a summary tile's figure.
    pub text: Color,
    /// Quieter text: a column head, a tile's caption, a time or count.
    pub subdued: Color,
    /// Something only the person can settle.
    pub attention: Color,
}

impl FlakeHuntPalette {
    pub const ORIGINAL: Self = Self {
        title: Color::rgb(226, 229, 239),
        chat_link_label: Color::rgb(144, 181, 245),
        heading_band: Color::rgb(29, 32, 41),
        heading: Color::rgb(144, 181, 245),
        text: Color::rgb(221, 225, 235),
        subdued: Color::rgb(167, 174, 190),
        attention: Color::rgb(236, 168, 176),
    };

    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.chat_link_label = accent.recolor(self.chat_link_label, Role::Accent);
        self.heading = accent.recolor(self.heading, Role::Accent);
    }
}

/// The text sizes of the Flake hunt panel, in logical pixels at the designed
/// text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlakeHuntTypography {
    /// Every row, caption and control label on the Flake hunt page.
    pub text: f32,
    /// The Flake hunt page's title, and a summary tile's figure.
    pub title: f32,
}

impl FlakeHuntTypography {
    pub const ORIGINAL: Self = Self {
        text: 15.0,
        title: 21.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the Flake
/// hunt panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlakeHuntShape {
    pub button: i32,
    /// The corner of a summary tile and of a table row's band.
    pub heading_band: i32,
}

impl FlakeHuntShape {
    pub const ORIGINAL: Self = Self {
        button: 8,
        heading_band: 8,
    };
}

/// The layout distances of the Flake hunt panel, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FlakeHuntSpacing {
    pub line_height: i32,
}

impl FlakeHuntSpacing {
    pub const ORIGINAL: Self = Self { line_height: 26 };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.flake_hunt.title", "mutator.window.background"),
    Pair::text("mutator.flake_hunt.text", "mutator.window.background"),
    Pair::text("mutator.flake_hunt.subdued", "mutator.window.background"),
    Pair::text("mutator.flake_hunt.attention", "mutator.window.background"),
    Pair::text("mutator.flake_hunt.heading", "mutator.window.background"),
    Pair::text(
        "mutator.flake_hunt.chat_link_label",
        "mutator.window.background",
    ),
    Pair::text(
        "mutator.flake_hunt.heading",
        "mutator.flake_hunt.heading_band",
    ),
    Pair::text("mutator.flake_hunt.text", "mutator.flake_hunt.heading_band"),
    Pair::text(
        "mutator.flake_hunt.subdued",
        "mutator.flake_hunt.heading_band",
    ),
    Pair::text(
        "mutator.flake_hunt.attention",
        "mutator.flake_hunt.heading_band",
    ),
    Pair::text(
        "mutator.flake_hunt.chat_link_label",
        "mutator.flake_hunt.heading_band",
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
