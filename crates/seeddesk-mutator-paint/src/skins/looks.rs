//! Builds Look values for Mutator controls from seeddesk_ui::appearance::theme::mutator roles and
//! theme corner styles. The Mutator interface paints opaque (crate::Color::from_theme), so looks
//! strip role alpha via u8::MAX.

pub mod dialogs;
pub mod flake_hunt;
pub mod header;
pub mod manager;
pub mod overlays;
pub mod plan;
pub mod questions;
pub mod search;
pub mod settings;
pub mod sidebar;
pub mod test_jobs;
pub mod transcript;
pub mod window;
pub mod wishlist;

use crate::{scrollbar_width, Color, INSTRUCTION_OUTLINE};
use seeddesk_ui::appearance::skin::{Corner, Corners, Family, Look};
use seeddesk_ui::appearance::theme::{self, mutator::MutatorPalette};

pub(super) fn mutator() -> Look {
    Look::new(Family::Mutator)
}

pub(super) fn role(read: impl FnOnce(&MutatorPalette) -> theme::Color) -> theme::Color {
    theme::with(|theme| read(&theme.palette.mutator)).with_alpha(u8::MAX)
}

pub fn color(color: Color) -> theme::Color {
    theme::Color::rgb(color.0, color.1, color.2)
}

/// Every corner reaching `radius` logical pixels, as the window measured it,
/// in the style the theme draws its corners in.
pub fn corners(radius: i32) -> Corners {
    if radius <= 0 {
        return Corners::SQUARE;
    }
    Corners::all(theme::with(|theme| {
        Corner::themed(&theme.shape, radius as f32)
    }))
}

pub fn plate(face: Color, radius: i32) -> Look {
    mutator().rest(color(face)).corners(corners(radius))
}

pub fn outlined(face: Color, edge: Color, width: i32, radius: i32) -> Look {
    plate(face, radius).edge(width, color(edge))
}

pub fn outlined_only(edge: Color, width: i32, radius: i32) -> Look {
    mutator().corners(corners(radius)).edge(width, color(edge))
}

pub fn scrollbar() -> Look {
    mutator()
        .rest(role(|palette| palette.window.scrollbar_track))
        .mark(role(|palette| palette.window.scrollbar_thumb))
        .corners(corners(scrollbar_width() / 2))
}

/// A popup menu's card, and a hover card's: its face inside a one-pixel
/// edge.
pub fn menu() -> Look {
    mutator()
        .rest(role(|palette| palette.menu.fill))
        .edge(1, role(|palette| palette.menu.edge))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.menu.radius
        })))
}

pub fn menu_item() -> Look {
    let hover = role(|palette| palette.menu.hover);
    mutator()
        .hover(hover)
        .selected(hover)
        .corners(corners(theme::with(|theme| theme.shape.mutator.menu.item)))
}

pub fn card_edged(edge: theme::Color) -> Look {
    mutator()
        .rest(role(|palette| palette.card.fill))
        .edge(1, edge.with_alpha(u8::MAX))
        .corners(corners(theme::with(|theme| {
            theme.shape.mutator.card.radius
        })))
}

pub fn card() -> Look {
    card_edged(role(|palette| palette.card.edge))
}

pub fn trusted_card() -> Look {
    card_edged(role(|palette| palette.card.trusted_edge))
}

/// One message of the conversation: its bubble in `face`, which the
/// conversation works out from who spoke and whether it was said yet, and
/// for the Mutator's own instructions an outline in `outline`.
pub fn chat_bubble(face: Color, outline: Option<Color>) -> Look {
    let radius = theme::with(|theme| theme.shape.mutator.transcript.bubble);
    let bubble = plate(face, radius);
    match outline {
        Some(outline) => bubble.edge(INSTRUCTION_OUTLINE, color(outline)),
        None => bubble,
    }
}

/// The message field: its well, lit while it holds the keyboard, and ringed
/// in `ring` while it writes a question's answer.
pub fn message_field(focused: bool, ring: Option<Color>) -> Look {
    let well = role(|palette| {
        if focused {
            palette.transcript.message_field_focused
        } else {
            palette.transcript.message_field
        }
    });
    let field = mutator().rest(well).corners(corners(theme::with(|theme| {
        theme.shape.mutator.transcript.message_field
    })));
    match ring {
        Some(ring) => field.edge(2, color(ring)),
        None => field,
    }
}

/// What every field the window types into marks its words with: the band
/// behind the chosen ones as its selected face, the edge along the band's
/// foot that marks it where it cannot stand apart, and its caret as its mark.
pub fn field_marks() -> Look {
    mutator()
        .selected(role(|palette| palette.window.selection))
        .edge(1, role(|palette| palette.window.focus_ring))
        .mark(role(|palette| palette.field.caret))
}
