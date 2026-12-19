//! The skins of the surfaces controls stand on: menus and their items,
//! dialogs, tooltips, cards, notifications, pop-ups, the lock screen's field
//! and a conversation's bubbles.
//!
//! Each kind's painter matches the variant the theme chooses against every
//! variant it carries ([`Kind::variants`]), standard last; a kind that
//! carries standard alone matches nothing else yet.
#![allow(clippy::match_single_binding)]

use super::super::theme::Theme;
use super::bevelled;
use super::controls::face;
use super::vitrail;
use super::{Area, Kind, Look, Painter, Part, State, BEVELLED, VITRAIL};

/// How wide the strip along a notification's leading edge is, in logical
/// pixels, while it has not been read.
pub const UNREAD_STRIP: i32 = 3;

pub fn menu_panel(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::MenuPanel.variant_for(theme, look) {
        BEVELLED => bevelled::raised(painter, area, look.rest, look.bevel_in(theme), false),
        super::WOVEN => {
            face(painter, area, look, State::REST);
            super::woven::hem(painter, theme, area, look, State::REST);
        }
        VITRAIL => {
            face(painter, area, look, State::REST);
            vitrail::surface_crown(painter, theme, area, look, 4, 0.56);
        }
        _ => face(painter, area, look, State::REST),
    }
}

/// One item of a menu: lit while it is pointed at or chosen, and nothing
/// over the menu's plate otherwise. Its words and marks are its menu's to
/// place.
pub fn menu_item(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::MenuItem, area, look, state);
    match Kind::MenuItem.variant_for(theme, look) {
        VITRAIL => {
            if let Some(shaped) = look.shaped(area, state) {
                painter.part(Part::State);
                painter.shaped(&shaped);
            }
            vitrail::menu_item_overlay(painter, theme, area, look, state);
        }
        _ => {
            if let Some(shaped) = look.shaped(area, state) {
                painter.part(Part::State);
                painter.shaped(&shaped);
            }
        }
    }
}

/// The strip along the leading edge of a lit item, in `look`'s mark colour,
/// which says which item the keyboard is standing on.
pub fn menu_marker(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::MenuItem.variant_for(theme, look) {
        _ => {
            painter.part(Part::Mark);
            painter.fill(area, look.mark);
        }
    }
}

pub fn menu_separator(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::MenuItem.variant_for(theme, look) {
        _ => {
            if let Some(color) = look.rest {
                painter.part(Part::Edge);
                painter.fill(area, color);
            }
        }
    }
}

pub fn dialog(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    painter.dialog_plate(area);
    match Kind::Dialog.variant_for(theme, look) {
        BEVELLED => bevelled::slab(painter, theme, area, look),
        VITRAIL => {
            face(painter, area, look, State::REST);
            vitrail::surface_crown(painter, theme, area, look, 6, 0.72);
        }
        _ => face(painter, area, look, State::REST),
    }
}

pub fn tooltip(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::Tooltip.variant_for(theme, look) {
        BEVELLED => bevelled::raised(painter, area, look.rest, look.bevel_in(theme), false),
        VITRAIL => {
            face(painter, area, look, State::REST);
            vitrail::surface_crown(painter, theme, area, look, 3, 0.58);
        }
        _ => face(painter, area, look, State::REST),
    }
}

pub fn card(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::Card, area, look, state);
    match Kind::Card.variant_for(theme, look) {
        BEVELLED => bevelled::raised(painter, area, look.face(state), look.bevel_in(theme), false),
        super::WOVEN => {
            face(painter, area, look, state);
            super::woven::hem(painter, theme, area, look, state);
        }
        VITRAIL => {
            face(painter, area, look, state);
            vitrail::card_overlay(painter, theme, area, look, state);
        }
        _ => face(painter, area, look, state),
    }
}

pub fn popup(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::Popup.variant_for(theme, look) {
        super::WOVEN => {
            face(painter, area, look, State::REST);
            super::woven::hem(painter, theme, area, look, State::REST);
        }
        VITRAIL => {
            face(painter, area, look, State::REST);
            vitrail::surface_crown(painter, theme, area, look, 5, 0.64);
        }
        _ => face(painter, area, look, State::REST),
    }
}

/// Notification card: draws face (selected face when chosen), outline (`look`'s attention face when
/// `state.attention`), and a leading-edge `UNREAD_STRIP` in `look.mark` when unread.
pub fn notification(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
    unread: bool,
) {
    let look = &painter.settle(Kind::Notification, area, look, state);
    let variant = Kind::Notification.variant_for(theme, look);
    let urgent = state.attention;
    let edge = look.edge.map(|edge| super::Edge {
        color: look.attention.filter(|_| urgent).unwrap_or(edge.color),
        ..edge
    });
    let plate = Look {
        edge,
        attention: None,
        ..*look
    };
    face(painter, area, &plate, state.attention(false));
    if variant == VITRAIL {
        vitrail::surface_crown(painter, theme, area, &plate, 5, 0.78);
    } else if variant == super::WOVEN {
        super::woven::hem(painter, theme, area, &plate, state);
    }
    if unread {
        painter.part(Part::Mark);
        painter.fill(
            Area {
                width: UNREAD_STRIP,
                ..area
            },
            look.mark,
        );
    }
}

/// The lock screen's passphrase field: its face, its outline — which says
/// whether an answer is being checked or was refused — and what it casts.
pub fn lock_field(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::LockField, area, look, state);
    match Kind::LockField.variant_for(theme, look) {
        VITRAIL => {
            face(painter, area, look, state);
            vitrail::lock_field_overlay(painter, theme, area, look, state);
        }
        _ => face(painter, area, look, state),
    }
}

pub fn chat_bubble(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    let look = &painter.settle(Kind::ChatBubble, area, look, state);
    match Kind::ChatBubble.variant_for(theme, look) {
        VITRAIL => {
            face(painter, area, look, state);
            vitrail::chat_bubble_overlay(painter, theme, area, look, state);
        }
        super::LOTUS if !super::super::high_contrast() => {
            super::controls::lotus(painter, area, look, state)
        }
        _ => face(painter, area, look, state),
    }
}
