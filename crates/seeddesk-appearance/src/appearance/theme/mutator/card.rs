//! A card standing over the conversation — the picker, a consent card, the
//! changed-file card — and the veils behind it.

use super::super::readability::{Pair, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardPalette {
    /// The content column dimmed behind a card standing over the conversation.
    pub veil: Color,
    pub edge: Color,
    pub fill: Color,
    /// The whole window dimmed behind a trusted card that asks for a decision.
    pub modal_veil: Color,
    pub trusted_edge: Color,
    pub trusted_title: Color,
    /// The caution on a trusted card that only a press on it approves.
    pub trusted_notice: Color,
}

impl CardPalette {
    pub const ORIGINAL: Self = Self {
        veil: Color::rgba(12, 13, 17, 224),
        edge: Color::rgb(62, 66, 82),
        fill: Color::rgb(31, 34, 43),
        modal_veil: Color::rgba(8, 9, 12, 232),
        trusted_edge: Color::rgb(92, 65, 48),
        trusted_title: Color::rgb(249, 213, 176),
        trusted_notice: Color::rgb(202, 188, 154),
    };
}

/// The text sizes of a card standing over the conversation, in logical pixels
/// at the designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardTypography {
    pub trusted_title: f32,
}

impl CardTypography {
    pub const ORIGINAL: Self = Self {
        trusted_title: 21.0,
    };
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CardShape {
    /// The corner of a card standing over the conversation; its face inside the
    /// one-pixel edge rounds by one less.
    pub radius: i32,
}

impl CardShape {
    pub const ORIGINAL: Self = Self { radius: 18 };
}

pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.card.trusted_title", "mutator.card.fill"),
    Pair::text("mutator.card.trusted_notice", "mutator.card.fill"),
];

pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
