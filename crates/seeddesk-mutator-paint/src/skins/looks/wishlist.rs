//! The looks of wishlist (`theme::mutator::wishlist`).

use super::{corners, mutator, role};
use seeddesk_ui::appearance::skin::Look;
use seeddesk_ui::appearance::theme;

fn button_radius() -> i32 {
    theme::with(|theme| theme.shape.mutator.wishlist.button)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WishlistButton {
    Primary,
    Plain,
    Quiet,
    Removal,
    Waiting,
}

pub fn button(kind: WishlistButton) -> Look {
    mutator()
        .rest(role(|palette| match kind {
            WishlistButton::Primary => palette.transcript.wishlist_badge_fill,
            WishlistButton::Plain => palette.wishlist.button,
            WishlistButton::Quiet => palette.wishlist.chat_link,
            WishlistButton::Removal => palette.wishlist.removal,
            WishlistButton::Waiting => palette.window.pane_waiting_fill,
        }))
        .corners(corners(button_radius()))
}

pub fn entry_card() -> Look {
    mutator()
        .rest(role(|palette| palette.card.fill))
        .edge(1, role(|palette| palette.card.edge))
        .corners(corners(button_radius()))
}

pub fn reply_card(tone: WishlistTone) -> Look {
    match tone {
        WishlistTone::Objection => mutator().rest(role(|palette| palette.wishlist.objecting_band)),
        WishlistTone::Comment => mutator().rest(role(|palette| palette.wishlist.button)),
        WishlistTone::Request => mutator().rest(role(|palette| palette.window.pane_waiting_fill)),
        _ => return entry_card(),
    }
    .corners(corners(button_radius()))
}

pub fn support_tile() -> Look {
    mutator()
        .rest(role(|palette| palette.transcript.wishlist_badge_fill))
        .corners(corners(button_radius()))
}

pub fn order_track() -> Look {
    mutator()
        .rest(role(|palette| palette.wishlist.heading_band))
        .edge(1, role(|palette| palette.card.edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.wishlist.heading_band
        })))
}

pub fn order_chosen() -> Look {
    button(WishlistButton::Plain)
}

pub fn chip(chip: WishlistChip) -> Look {
    mutator()
        .rest(role(|palette| match chip {
            WishlistChip::Objection | WishlistChip::Removed => palette.wishlist.removal,
            WishlistChip::Chat => palette.transcript.chat_badge_fill,
            WishlistChip::Asked => palette.window.pane_waiting_fill,
        }))
        .corners(corners(button_radius()))
}

pub fn comment_field() -> Look {
    mutator()
        .rest(role(|palette| palette.field.fill))
        .edge(1, role(|palette| palette.card.edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.wishlist.comment_field
        })))
}

/// What an opened entry's line stands on. Lines of one block share it, so a
/// reply reads as one card however many rows it wraps into.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WishlistTone {
    Page,
    Section,
    Support,
    Objection,
    Comment,
    Request,
    Carried,
}

impl WishlistTone {
    pub const fn carded(self) -> bool {
        !matches!(self, Self::Page | Self::Section)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WishlistChip {
    Objection,
    Chat,
    Asked,
    Removed,
}
