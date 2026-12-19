//! The window as a whole: its background, selections, scrollbars, panes and the
//! marks drawn anywhere in it.

use super::super::super::Role;
use super::super::readability::{Pair, PairGroup, Status};
use super::super::{AccentRoles, Color};
use super::Fraction;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowPalette {
    /// The outline around the control the keyboard has reached, and its hold
    /// bar.
    pub focus_ring: Color,
    pub thinking_bubble: Color,
    /// What a picture with transparent pixels is drawn over in the message
    /// field.
    pub picture_backing: Color,
    pub scrollbar_track: Color,
    pub scrollbar_thumb: Color,
    pub background: Color,
    pub selection: Color,
    pub pane_fill: Color,
    pub pane_border: Color,
    pub pane_attention_border: Color,
    pub pane_title_fill: Color,
    pub pane_title_hover: Color,
    pub pane_title: Color,
    pub pane_waiting_fill: Color,
    pub pane_waiting_text: Color,
    pub empty_title: Color,
    pub empty_hint: Color,
    pub empty_note: Color,
}

impl WindowPalette {
    pub const ORIGINAL: Self = Self {
        focus_ring: Color::rgb(120, 180, 255),
        thinking_bubble: Color::rgb(50, 55, 69),
        picture_backing: Color::rgb(42, 45, 56),
        scrollbar_track: Color::rgb(30, 33, 42),
        scrollbar_thumb: Color::rgb(101, 107, 126),
        background: Color::rgb(20, 22, 28),
        selection: Color::rgb(21, 58, 142),
        pane_fill: Color::rgb(27, 29, 37),
        pane_border: Color::rgb(48, 52, 64),
        pane_attention_border: Color::rgb(229, 177, 82),
        pane_title_fill: Color::rgb(35, 38, 49),
        pane_title_hover: Color::rgb(49, 53, 68),
        pane_title: Color::rgb(232, 235, 243),
        pane_waiting_fill: Color::rgb(96, 68, 24),
        pane_waiting_text: Color::rgb(255, 222, 150),
        empty_title: Color::rgb(214, 217, 227),
        empty_hint: Color::rgb(140, 145, 160),
        empty_note: Color::rgb(122, 127, 142),
    };

    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.selection = accent.recolor(self.selection, Role::Selection);
    }
}

/// The text sizes of the Mutator window as a whole, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowTypography {
    pub file_review: f32,
    pub empty_title: f32,
    pub empty_hint: f32,
    pub empty_note: f32,
}

impl WindowTypography {
    pub const ORIGINAL: Self = Self {
        file_review: 14.0,
        empty_title: 22.0,
        empty_hint: 14.0,
        empty_note: 13.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the Mutator
/// window as a whole.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowShape {
    /// The tail of the thinking bubble, softening its outline and tip.
    pub thinking_tail: Fraction,
    /// The radius of each hopping dot in the thinking bubble.
    pub thinking_dot: Fraction,
    pub pane: i32,
}

impl WindowShape {
    pub const ORIGINAL: Self = Self {
        thinking_tail: Fraction(2.0),
        thinking_dot: Fraction(3.5),
        pane: 8,
    };
}

/// The layout distances of the Mutator window as a whole, in logical pixels at
/// the designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WindowSpacing {
    pub chat_search_wheel_step: i32,
    /// The width of a scrollbar; its half rounds the track and thumb ends.
    pub scrollbar_width: i32,
    pub thinking_bubble_width: i32,
    /// The height of the thinking bubble, without its tail.
    pub thinking_bubble_height: i32,
    /// The widest a pane is worth growing before another column serves better.
    pub useful_pane_width: i32,
}

impl WindowSpacing {
    pub const ORIGINAL: Self = Self {
        chat_search_wheel_step: 48,
        scrollbar_width: 6,
        thinking_bubble_width: 63,
        thinking_bubble_height: 34,
        useful_pane_width: 900,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::mark(
        "mutator.window.scrollbar_thumb",
        "mutator.window.scrollbar_track",
    ),
    Pair::text(
        "mutator.window.pane_title",
        "mutator.window.pane_title_fill",
    ),
    Pair::text(
        "mutator.window.pane_title",
        "mutator.window.pane_title_hover",
    ),
    Pair::mark(
        "mutator.window.pane_attention_border",
        "mutator.window.background",
    ),
    Pair::text(
        "mutator.window.pane_waiting_text",
        "mutator.window.pane_waiting_fill",
    ),
    Pair::text("mutator.window.empty_title", "mutator.window.background"),
    Pair::text("mutator.window.empty_hint", "mutator.window.background"),
    Pair::text("mutator.window.empty_note", "mutator.window.background"),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::mark(
        &["mutator.window.focus_ring"],
        &[
            "mutator.window.background",
            "mutator.sidebar.background",
            "mutator.header.fill",
            "mutator.card.fill",
            "mutator.menu.fill",
            "mutator.window.selection",
        ],
    ),
    // The band behind selected text, wherever text can be swept, and the
    // edge that also marks it where its band cannot stand apart from what it
    // is swept over without dimming the text on it
    PairGroup::selection(
        &["mutator.window.selection"],
        &[
            "mutator.window.background",
            "mutator.field.fill",
            "mutator.card.fill",
            "mutator.header.fill",
            "mutator.transcript.message_field",
            "mutator.transcript.message_field_focused",
            "mutator.transcript.user_bubble",
            "mutator.transcript.system_bubble",
            "mutator.transcript.answer_bubble",
            "mutator.transcript.failure_bubble",
            "mutator.transcript.instruction_bubble",
            "mutator.status.gate_running_bubble",
            "mutator.status.gate_succeeded_bubble",
            "mutator.status.gate_warning_bubble",
            "mutator.review.target_line",
            "mutator.review.added_wash",
            "mutator.review.removed_wash",
            "mutator.review.changed_files_row_hover",
            "mutator.review.changed_files_row_highlight",
            "mutator.settings.row",
            "mutator.settings.command_box",
            "mutator.manager.reading_pane",
            "mutator.wishlist.heading_band",
            "mutator.wishlist.objecting_band",
            "mutator.questions.sheet_fill",
        ],
    )
    .cued("mutator.window.focus_ring"),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
