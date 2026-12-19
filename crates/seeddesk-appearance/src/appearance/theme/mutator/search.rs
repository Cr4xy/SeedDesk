//! The search over every chat.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchPalette {
    pub card: Color,
    pub card_edge: Color,
    /// The band behind the quote the keyboard stands on.
    pub quote_highlight: Color,
    pub title: Color,
    pub quote: Color,
    /// Labels and counts in the timeline, card headings, quotes and progress
    /// line.
    pub label: Color,
    /// The face of the timeline panel of matches per day.
    pub timeline: Color,
    pub strip_track: Color,
    /// Matches in working chats, in the timeline's bars and legend.
    pub working: Color,
    /// Matches in archived chats, in the timeline's bars and legend.
    pub archived: Color,
    pub archived_badge: Color,
    pub selected_scope: Color,
    pub field_edge: Color,
    /// The backdrop behind the timeline's day under the pointer.
    pub bar_hover: Color,
    /// The floor line under a timeline day without matches.
    pub empty_day: Color,
    /// What a timeline bar under the pointer is brightened toward.
    pub bar_hover_tint: Color,
    /// The tick on the timeline's axis where a month begins.
    pub month_tick: Color,
    /// The mark at the left of the quote the keyboard stands on.
    pub quote_marker: Color,
    pub archived_badge_label: Color,
    /// What a strip mark is brightened toward when pointed at or highlighted.
    pub strip_mark_tint: Color,
}

impl SearchPalette {
    pub const ORIGINAL: Self = Self {
        card: Color::rgb(33, 37, 47),
        card_edge: Color::rgb(52, 58, 74),
        quote_highlight: Color::rgb(58, 65, 83),
        title: Color::rgb(224, 229, 242),
        quote: Color::rgb(205, 210, 223),
        label: Color::rgb(166, 173, 192),
        timeline: Color::rgb(27, 30, 38),
        strip_track: Color::rgb(24, 27, 34),
        working: Color::rgb(112, 150, 236),
        archived: Color::rgb(122, 128, 146),
        archived_badge: Color::rgb(58, 62, 74),
        selected_scope: Color::rgb(70, 82, 120),
        field_edge: Color::rgb(86, 98, 137),
        bar_hover: Color::rgb(40, 45, 58),
        empty_day: Color::rgb(44, 48, 60),
        bar_hover_tint: Color::rgb(255, 255, 255),
        month_tick: Color::rgb(70, 76, 92),
        quote_marker: Color::rgb(153, 120, 255),
        archived_badge_label: Color::rgb(186, 191, 205),
        strip_mark_tint: Color::rgb(255, 236, 190),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.selected_scope = accent.recolor(self.selected_scope, Role::Selection);
        self.field_edge = accent.recolor(self.field_edge, Role::Focus);
        self.quote_marker = accent.recolor(self.quote_marker, Role::Focus);
    }
}

/// The text sizes of the search over every chat, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchTypography {
    /// The search query as a press maps it to a caret position.
    pub field: f32,
    /// The line under the field, the button labels and the empty-list message.
    pub summary: f32,
    /// Labels and counts in the timeline, card headings and quotes.
    pub label: f32,
    pub title: f32,
    pub quote: f32,
}

impl SearchTypography {
    pub const ORIGINAL: Self = Self {
        field: 14.0,
        summary: 13.0,
        label: 12.0,
        title: 14.5,
        quote: 13.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the search
/// over every chat.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchShape {
    /// The corner of the scope, order and Show all days buttons.
    pub button: i32,
    /// The corner of the search field; its face inside the edge rounds one
    /// less.
    pub field: i32,
    pub timeline: i32,
    pub legend_swatch: i32,
    /// The corner of a result card; its face inside the edge rounds one less.
    pub card: i32,
    pub quote_highlight: i32,
    pub archived_badge: i32,
    pub strip: i32,
}

impl SearchShape {
    pub const ORIGINAL: Self = Self {
        button: 8,
        field: 9,
        timeline: 10,
        legend_swatch: 2,
        card: 10,
        quote_highlight: 7,
        archived_badge: 10,
        strip: 3,
    };
}

/// The layout distances of the search over every chat, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SearchSpacing {
    /// The height of the search field and the buttons in its row.
    pub control_height: i32,
    pub timeline_height: i32,
    pub card_padding: i32,
    pub heading_height: i32,
    pub strip_height: i32,
    pub quote_height: i32,
    pub card_gap: i32,
    /// The column a quote's speaker and time stand in, left of its words.
    pub quote_label_width: i32,
}

impl SearchSpacing {
    pub const ORIGINAL: Self = Self {
        control_height: 34,
        timeline_height: 96,
        card_padding: 10,
        heading_height: 26,
        strip_height: 16,
        quote_height: 26,
        card_gap: 10,
        quote_label_width: 176,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.search.label", "mutator.window.background"),
    Pair::mark("mutator.search.field_edge", "mutator.window.background"),
    Pair::selection("mutator.search.selected_scope", "mutator.window.background"),
    Pair::text("mutator.search.label", "mutator.search.timeline"),
    Pair::mark("mutator.search.working", "mutator.search.timeline"),
    Pair::mark("mutator.search.archived", "mutator.search.timeline"),
    Pair::text("mutator.search.title", "mutator.search.card"),
    Pair::text("mutator.search.label", "mutator.search.card"),
    Pair::text("mutator.search.quote", "mutator.search.card"),
    Pair::text(
        "mutator.search.archived_badge_label",
        "mutator.search.archived_badge",
    ),
    Pair::selection("mutator.search.quote_highlight", "mutator.search.card"),
    Pair::text("mutator.search.label", "mutator.search.quote_highlight"),
    Pair::text("mutator.search.quote", "mutator.search.quote_highlight"),
    Pair::mark(
        "mutator.search.quote_marker",
        "mutator.search.quote_highlight",
    ),
    Pair::text("mutator.search.quote", "mutator.transcript.find_match"),
    Pair::text(
        "mutator.search.quote",
        "mutator.transcript.find_current_match",
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
