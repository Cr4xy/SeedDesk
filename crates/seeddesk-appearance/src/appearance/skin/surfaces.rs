//! The skins of the surfaces controls stand on: menus and their items,
//! dialogs, tooltips, cards, notifications, pop-ups, the lock screen's field
//! and a conversation's bubbles.
//!
//! Each kind's painter matches the variant its surface resolves ([`Kind::variant_for`]) against
//! every variant it carries ([`Kind::variants`]), standard last; a kind that carries standard
//! alone matches nothing else.
#![allow(clippy::match_single_binding)]

use super::super::theme::Theme;
use super::bevelled;
use super::controls::face;
use super::recipe::{drawn, Subject};
use super::{Area, Kind, Look, Painter, Part, State, BEVELLED};

/// How wide the strip along a notification's leading edge is, in logical
/// pixels, while it has not been read.
pub const UNREAD_STRIP: i32 = 3;

/// A plate that has no state: by its recipe, or else as `variant` draws it.
fn plated(
    painter: &mut dyn Painter,
    theme: &Theme,
    kind: Kind,
    area: Area,
    look: &Look,
    variant: &dyn Fn(&mut dyn Painter, &Theme, Area, &Look),
) {
    let subject = Subject::new(kind, std::slice::from_ref(&area), look, State::REST);
    let mut standard = |painter: &mut dyn Painter| variant(painter, theme, area, look);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        variant(painter, theme, area, look);
    }
}

pub fn menu_panel(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    plated(
        painter,
        theme,
        Kind::MenuPanel,
        area,
        look,
        &menu_panel_variant,
    );
}

fn menu_panel_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::MenuPanel.variant_for(theme, look) {
        BEVELLED => bevelled::raised(painter, area, look.rest, look.bevel_in(theme), false),
        _ => face(painter, area, look, State::REST),
    }
}

/// One item of a menu: lit while it is pointed at or chosen, and nothing
/// over the menu's plate otherwise. Its words and marks are its menu's to
/// place.
pub fn menu_item(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::MenuItem, area, look, state);
    let subject = Subject::new(Kind::MenuItem, std::slice::from_ref(&area), look, state);
    let mut standard =
        |painter: &mut dyn Painter| menu_item_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        menu_item_variant(painter, theme, area, look, state);
    }
}

fn menu_item_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    match Kind::MenuItem.variant_for(theme, look) {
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
    plated(painter, theme, Kind::Dialog, area, look, &dialog_variant);
}

fn dialog_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::Dialog.variant_for(theme, look) {
        BEVELLED => bevelled::slab(painter, theme, area, look),
        _ => face(painter, area, look, State::REST),
    }
}

pub fn tooltip(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    plated(painter, theme, Kind::Tooltip, area, look, &tooltip_variant);
}

fn tooltip_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::Tooltip.variant_for(theme, look) {
        BEVELLED => bevelled::raised(painter, area, look.rest, look.bevel_in(theme), false),
        _ => face(painter, area, look, State::REST),
    }
}

pub fn card(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::Card, area, look, state);
    let subject = Subject::new(Kind::Card, std::slice::from_ref(&area), look, state);
    let mut standard = |painter: &mut dyn Painter| card_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        card_variant(painter, theme, area, look, state);
    }
}

fn card_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    match Kind::Card.variant_for(theme, look) {
        BEVELLED => bevelled::raised(painter, area, look.face(state), look.bevel_in(theme), false),
        _ => face(painter, area, look, state),
    }
}

pub fn popup(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    plated(painter, theme, Kind::Popup, area, look, &popup_variant);
}

fn popup_variant(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look) {
    match Kind::Popup.variant_for(theme, look) {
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
    let subject = Subject {
        attention: look.attention,
        ..Subject::new(
            Kind::Notification,
            std::slice::from_ref(&area),
            &plate,
            state,
        )
    };
    let mut standard = |painter: &mut dyn Painter| {
        notification_variant(painter, theme, area, &plate, state);
    };
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        notification_variant(painter, theme, area, &plate, state);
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

fn notification_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    plate: &Look,
    state: State,
) {
    face(painter, area, plate, state.attention(false));
    match Kind::Notification.variant_for(theme, plate) {
        _ => {}
    }
}

/// The lock screen's passphrase field: its face, its outline — which says
/// whether an answer is being checked or was refused — and what it casts.
pub fn lock_field(painter: &mut dyn Painter, theme: &Theme, area: Area, look: &Look, state: State) {
    let look = &painter.settle(Kind::LockField, area, look, state);
    let subject = Subject::new(Kind::LockField, std::slice::from_ref(&area), look, state);
    let mut standard =
        |painter: &mut dyn Painter| lock_field_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        lock_field_variant(painter, theme, area, look, state);
    }
}

fn lock_field_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    match Kind::LockField.variant_for(theme, look) {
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
    let subject = Subject::new(Kind::ChatBubble, std::slice::from_ref(&area), look, state);
    let mut standard =
        |painter: &mut dyn Painter| chat_bubble_variant(painter, theme, area, look, state);
    if !drawn(painter, theme, &subject, Some(&mut standard)) {
        chat_bubble_variant(painter, theme, area, look, state);
    }
}

fn chat_bubble_variant(
    painter: &mut dyn Painter,
    theme: &Theme,
    area: Area,
    look: &Look,
    state: State,
) {
    match Kind::ChatBubble.variant_for(theme, look) {
        _ => face(painter, area, look, state),
    }
}
