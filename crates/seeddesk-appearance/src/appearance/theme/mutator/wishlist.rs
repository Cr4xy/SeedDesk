//! The Harness wishlist.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistPalette {
    pub title: Color,
    /// The face of the Previous and Next page turns.
    pub chat_link: Color,
    /// The face of the Delete control and of a mark counting objections.
    pub removal: Color,
    /// The face of an ordinary wishlist control, of the order in force and
    /// of the person's own comment on an opened entry.
    pub button: Color,
    /// The label of a delete control or an objection mark.
    pub removal_label: Color,
    /// A link that opens a chat, the link back to the list, and the label of
    /// the page turns.
    pub chat_link_label: Color,
    /// The label on an ordinary wishlist control and the person's own comment.
    pub button_label: Color,
    /// The card of an objecting chat's reply.
    pub objecting_band: Color,
    /// The band the list's three orders stand in.
    pub heading_band: Color,
    pub objecting_subdued: Color,
    pub objecting_text: Color,
    pub subdued: Color,
    /// A section's label and the rule beside it.
    pub heading: Color,
    pub text: Color,
}

impl WishlistPalette {
    pub const ORIGINAL: Self = Self {
        title: Color::rgb(226, 229, 239),
        chat_link: Color::rgb(29, 32, 41),
        removal: Color::rgb(56, 38, 44),
        button: Color::rgb(43, 48, 62),
        removal_label: Color::rgb(236, 168, 176),
        chat_link_label: Color::rgb(144, 181, 245),
        button_label: Color::rgb(226, 229, 239),
        objecting_band: Color::rgb(56, 38, 44),
        heading_band: Color::rgb(29, 32, 41),
        objecting_subdued: Color::rgb(206, 160, 166),
        objecting_text: Color::rgb(236, 168, 176),
        subdued: Color::rgb(167, 174, 190),
        heading: Color::rgb(144, 181, 245),
        text: Color::rgb(221, 225, 235),
    };

    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.chat_link_label = accent.recolor(self.chat_link_label, Role::Accent);
        self.heading = accent.recolor(self.heading, Role::Accent);
    }
}

/// The text sizes of the Harness wishlist, in logical pixels at the designed
/// text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistTypography {
    /// Every line, control label and comment on the wishlist page.
    pub text: f32,
    pub title: f32,
}

impl WishlistTypography {
    pub const ORIGINAL: Self = Self {
        text: 15.0,
        title: 21.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the Harness
/// wishlist.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistShape {
    /// The corner of a wishlist control, card, mark or chat link.
    pub button: i32,
    pub heading_band: i32,
    pub comment_field: i32,
}

impl WishlistShape {
    pub const ORIGINAL: Self = Self {
        button: 8,
        heading_band: 8,
        comment_field: 8,
    };
}

/// The layout distances of the Harness wishlist, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WishlistSpacing {
    /// The height of the sidebar row shared by Harness wishlist and Test Jobs.
    pub sidebar_row_height: i32,
    pub line_height: i32,
}

impl WishlistSpacing {
    pub const ORIGINAL: Self = Self {
        sidebar_row_height: 40,
        line_height: 24,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.wishlist.title", "mutator.window.background"),
    Pair::text("mutator.wishlist.text", "mutator.window.background"),
    Pair::text("mutator.wishlist.subdued", "mutator.window.background"),
    Pair::text(
        "mutator.wishlist.objecting_text",
        "mutator.window.background",
    ),
    Pair::text(
        "mutator.wishlist.objecting_subdued",
        "mutator.window.background",
    ),
    Pair::text("mutator.wishlist.subdued", "mutator.wishlist.heading_band"),
    Pair::text(
        "mutator.wishlist.objecting_text",
        "mutator.wishlist.objecting_band",
    ),
    Pair::text("mutator.wishlist.text", "mutator.window.selection"),
    Pair::text("mutator.wishlist.subdued", "mutator.window.selection"),
    Pair::text("mutator.wishlist.heading", "mutator.window.selection"),
    Pair::text(
        "mutator.wishlist.objecting_text",
        "mutator.window.selection",
    ),
    Pair::text(
        "mutator.wishlist.objecting_subdued",
        "mutator.window.selection",
    ),
    Pair::text("mutator.wishlist.button_label", "mutator.wishlist.button"),
    Pair::text(
        "mutator.wishlist.chat_link_label",
        "mutator.wishlist.chat_link",
    ),
    Pair::text("mutator.wishlist.removal_label", "mutator.wishlist.removal"),
    Pair::text(
        "mutator.wishlist.chat_link_label",
        "mutator.window.background",
    ),
    // A listed entry's card, the groove its orders stand in, and the card of
    // a supporting chat's reply with the link that opens that chat.
    Pair::text("mutator.wishlist.title", "mutator.card.fill"),
    Pair::text("mutator.wishlist.text", "mutator.card.fill"),
    Pair::text("mutator.wishlist.subdued", "mutator.card.fill"),
    Pair::text("mutator.wishlist.heading", "mutator.card.fill"),
    Pair::text("mutator.wishlist.chat_link_label", "mutator.card.fill"),
    Pair::text("mutator.sidebar.chat_coordinator", "mutator.card.fill"),
    Pair::text(
        "mutator.wishlist.objecting_subdued",
        "mutator.wishlist.objecting_band",
    ),
    Pair::text("mutator.wishlist.subdued", "mutator.wishlist.button"),
    Pair::selection(
        "mutator.window.selection",
        "mutator.wishlist.objecting_band",
    )
    .cued("mutator.window.focus_ring"),
    Pair::selection("mutator.window.selection", "mutator.wishlist.button")
        .cued("mutator.window.focus_ring"),
    Pair::selection(
        "mutator.window.selection",
        "mutator.window.pane_waiting_fill",
    )
    .cued("mutator.window.focus_ring"),
    Pair::text("mutator.wishlist.button_label", "mutator.window.selection"),
    Pair::text(
        "mutator.window.pane_waiting_text",
        "mutator.window.selection",
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
