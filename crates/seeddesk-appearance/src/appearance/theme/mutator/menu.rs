//! The popup menus and hover cards that open over any part of the window.

use super::super::readability::{Pair, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuPalette {
    /// The outline of a popup menu or hover card.
    pub edge: Color,
    /// The face of a popup menu or hover card.
    pub fill: Color,
    pub hover_card_text: Color,
    /// The heading of a card the pointer raises, dimmer than its text.
    pub hover_card_heading: Color,
    /// The item of a popup menu under the pointer or keyboard.
    pub hover: Color,
    pub text: Color,
    pub disabled_text: Color,
}

impl MenuPalette {
    pub const ORIGINAL: Self = Self {
        edge: Color::rgb(62, 66, 82),
        fill: Color::rgb(31, 34, 43),
        hover_card_text: Color::rgb(224, 229, 241),
        hover_card_heading: Color::rgb(148, 154, 170),
        hover: Color::rgb(58, 63, 77),
        text: Color::rgb(238, 240, 246),
        disabled_text: Color::rgb(112, 118, 134),
    };
}

/// The text sizes of the popup menus and hover cards, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuTypography {
    pub hover_card: f32,
    pub item: f32,
}

impl MenuTypography {
    pub const ORIGINAL: Self = Self {
        hover_card: 12.0,
        item: 14.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the popup
/// menus and hover cards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuShape {
    /// The corner of a popup menu or hover card.
    pub radius: i32,
    /// The corner of a popup menu item.
    pub item: i32,
}

impl MenuShape {
    pub const ORIGINAL: Self = Self {
        radius: 10,
        item: 7,
    };
}

/// The layout distances of the popup menus and hover cards, in logical pixels
/// at the designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MenuSpacing {
    /// The baseline of a hover card's heading, below the top of its row.
    pub hover_card_heading_baseline: i32,
    pub hover_card_heading_height: i32,
    /// The baseline of a hover card's text line, below the line's top.
    pub hover_card_text_baseline: i32,
    pub hover_card_line_height: i32,
    pub item_height: i32,
    pub item_baseline: i32,
}

impl MenuSpacing {
    pub const ORIGINAL: Self = Self {
        hover_card_heading_baseline: 11,
        hover_card_heading_height: 19,
        hover_card_text_baseline: 11,
        hover_card_line_height: 15,
        item_height: 34,
        item_baseline: 22,
    };
}

pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.menu.text", "mutator.menu.fill"),
    Pair::text("mutator.menu.text", "mutator.menu.hover"),
    Pair::selection("mutator.menu.hover", "mutator.menu.fill"),
    Pair::inactive("mutator.menu.disabled_text", "mutator.menu.fill"),
    Pair::text("mutator.menu.hover_card_text", "mutator.menu.fill"),
    Pair::text("mutator.menu.hover_card_heading", "mutator.menu.fill"),
    // The template dialog's message field, written in the hover card's colours
    Pair::text("mutator.menu.hover_card_text", "mutator.field.fill"),
    Pair::text("mutator.menu.hover_card_text", "mutator.window.selection"),
    Pair::text("mutator.menu.hover_card_heading", "mutator.field.fill"),
];

pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
