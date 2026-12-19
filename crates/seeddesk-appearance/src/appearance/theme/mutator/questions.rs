//! The question cards a chat asks the person.

use super::super::super::Role;
use super::super::readability::{Pair, PairGroup, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionPalette {
    pub row_hover: Color,
    /// A row in the footer naming an unanswered question.
    pub row_fill: Color,
    pub row_caption: Color,
    /// Footer captions, chevrons and pager labels before they take presses.
    pub footer_quiet: Color,
    pub row_text: Color,
    pub row_text_quiet: Color,
    pub row_chevron: Color,
    pub pager_hover: Color,
    /// The Earlier and Later controls paging through unanswered questions.
    pub pager: Color,
    pub pager_count: Color,
    pub sheet_fill: Color,
    pub sheet_edge: Color,
    /// Main text on the question card: the current tab, choice labels, live
    /// button labels.
    pub sheet_text: Color,
    /// Secondary text on the question card: notes, descriptions, other tabs,
    /// the status.
    pub sheet_muted: Color,
    /// The faintest text on the question card: keyboard hints and inactive
    /// labels.
    pub sheet_faint: Color,
    /// The status at the card's foot when sending the answer failed.
    pub sheet_failure: Color,
    pub choice_fill: Color,
    pub choice_hover: Color,
    pub choice_picked: Color,
    /// The card's title saying who asks.
    pub sheet_title: Color,
    pub tab_current: Color,
    pub tab_hover: Color,
    pub tab_fill: Color,
    /// The tick on the tab of an answered question.
    pub answered: Color,
    pub close_hover: Color,
    /// The ring of a choice that is not picked.
    pub radio: Color,
    /// The card's main button, such as Send answer, once it can act.
    pub primary: Color,
    /// The card's main button before it can act, still standing out.
    pub primary_inactive: Color,
    /// The card's other buttons, such as Decline, once they can act.
    pub secondary: Color,
    pub secondary_inactive: Color,
    pub primary_inactive_label: Color,
}

impl QuestionPalette {
    pub const ORIGINAL: Self = Self {
        row_hover: Color::rgb(46, 55, 73),
        row_fill: Color::rgb(35, 41, 54),
        row_caption: Color::rgb(156, 179, 213),
        footer_quiet: Color::rgb(109, 118, 135),
        row_text: Color::rgb(229, 234, 244),
        row_text_quiet: Color::rgb(129, 138, 155),
        row_chevron: Color::rgb(156, 179, 213),
        pager_hover: Color::rgb(229, 234, 244),
        pager: Color::rgb(156, 179, 213),
        pager_count: Color::rgb(139, 151, 172),
        sheet_fill: Color::rgb(30, 35, 47),
        sheet_edge: Color::rgb(62, 72, 96),
        sheet_text: Color::rgb(236, 240, 248),
        sheet_muted: Color::rgb(162, 172, 192),
        sheet_faint: Color::rgb(162, 172, 191),
        sheet_failure: Color::rgb(244, 138, 138),
        choice_fill: Color::rgb(37, 43, 57),
        choice_hover: Color::rgb(45, 52, 69),
        choice_picked: Color::rgb(49, 64, 95),
        sheet_title: Color::rgb(196, 208, 230),
        tab_current: Color::rgb(55, 72, 108),
        tab_hover: Color::rgb(46, 53, 70),
        tab_fill: Color::rgb(38, 44, 58),
        answered: Color::rgb(132, 214, 160),
        close_hover: Color::rgb(46, 53, 70),
        radio: Color::rgb(115, 125, 147),
        primary: Color::rgb(64, 98, 168),
        primary_inactive: Color::rgb(47, 60, 88),
        secondary: Color::rgb(46, 52, 66),
        secondary_inactive: Color::rgb(38, 43, 54),
        primary_inactive_label: Color::rgb(168, 180, 204),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.row_hover = accent.recolor(self.row_hover, Role::ActiveControl);
        self.tab_current = accent.recolor(self.tab_current, Role::ActiveControl);
        self.primary = accent.recolor(self.primary, Role::ActiveControl);
        self.choice_picked = accent.recolor(self.choice_picked, Role::Selection);
    }
}

/// The text sizes of the question cards, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionTypography {
    pub row_caption: f32,
    pub row_text: f32,
    pub row_chevron: f32,
    pub pager: f32,
    pub pager_count: f32,
    pub question: f32,
    pub sheet_title: f32,
    /// Small text on the card: tab labels, keyboard hints and the foot status.
    pub sheet_small: f32,
    pub button: f32,
    pub choice_label: f32,
    pub close: f32,
}

impl QuestionTypography {
    pub const ORIGINAL: Self = Self {
        row_caption: 11.0,
        row_text: 14.0,
        row_chevron: 18.0,
        pager: 12.0,
        pager_count: 11.0,
        question: 15.0,
        sheet_title: 13.0,
        sheet_small: 12.5,
        button: 13.0,
        choice_label: 14.0,
        close: 14.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the question
/// cards.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionShape {
    pub row: i32,
    /// The open question card; its face inside the edge rounds by one less.
    pub sheet: i32,
    pub choice: i32,
    pub button: i32,
    pub tab: i32,
    /// The dot marking the card's title.
    pub mark: i32,
}

impl QuestionShape {
    pub const ORIGINAL: Self = Self {
        row: 8,
        sheet: 14,
        choice: 10,
        button: 8,
        tab: 11,
        mark: 4,
    };
}

/// The layout distances of the question cards, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct QuestionSpacing {
    pub row_height: i32,
    pub pager_height: i32,
    pub sheet_title_height: i32,
    pub sheet_action_height: i32,
    pub sheet_small_line: i32,
    pub choice_label_line: i32,
    /// The widest a question's text is set, keeping lines readable on wide
    /// windows.
    pub sheet_text_room: i32,
}

impl QuestionSpacing {
    pub const ORIGINAL: Self = Self {
        row_height: 48,
        pager_height: 24,
        sheet_title_height: 28,
        sheet_action_height: 32,
        sheet_small_line: 17,
        choice_label_line: 20,
        sheet_text_room: 860,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::inactive(
        "mutator.questions.row_text_quiet",
        "mutator.questions.row_fill",
    ),
    Pair::inactive(
        "mutator.questions.sheet_faint",
        "mutator.questions.sheet_fill",
    ),
    Pair::inactive(
        "mutator.questions.primary_inactive_label",
        "mutator.questions.primary_inactive",
    ),
    Pair::inactive(
        "mutator.questions.sheet_faint",
        "mutator.questions.secondary_inactive",
    ),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::text(
        &[
            "mutator.questions.row_caption",
            "mutator.questions.row_text",
        ],
        &["mutator.questions.row_fill", "mutator.questions.row_hover"],
    ),
    PairGroup::mark(
        &["mutator.questions.row_chevron"],
        &["mutator.questions.row_fill", "mutator.questions.row_hover"],
    ),
    PairGroup::inactive(
        &["mutator.questions.footer_quiet"],
        &["mutator.questions.row_fill", "mutator.window.background"],
    ),
    PairGroup::text(
        &[
            "mutator.questions.pager",
            "mutator.questions.pager_hover",
            "mutator.questions.pager_count",
        ],
        &["mutator.window.background"],
    ),
    PairGroup::text(
        &[
            "mutator.questions.sheet_title",
            "mutator.questions.sheet_muted",
            "mutator.questions.sheet_failure",
        ],
        &["mutator.questions.sheet_fill"],
    ),
    PairGroup::selection(
        &[
            "mutator.questions.tab_current",
            "mutator.questions.choice_picked",
        ],
        &["mutator.questions.sheet_fill"],
    ),
    PairGroup::text(
        &["mutator.questions.sheet_muted"],
        &[
            "mutator.questions.close_hover",
            "mutator.questions.tab_fill",
            "mutator.questions.tab_hover",
            "mutator.window.selection",
        ],
    ),
    PairGroup::text(
        &["mutator.questions.sheet_text"],
        &[
            "mutator.questions.tab_current",
            "mutator.window.selection",
            "mutator.questions.primary",
            "mutator.questions.secondary",
        ],
    ),
    PairGroup::mark(
        &["mutator.questions.answered"],
        &[
            "mutator.questions.tab_current",
            "mutator.questions.tab_fill",
            "mutator.questions.tab_hover",
        ],
    ),
    PairGroup::text(
        &[
            "mutator.questions.sheet_text",
            "mutator.questions.sheet_muted",
            "mutator.questions.sheet_faint",
        ],
        &[
            "mutator.questions.choice_fill",
            "mutator.questions.choice_hover",
            "mutator.questions.choice_picked",
        ],
    ),
    PairGroup::mark(
        &["mutator.questions.radio"],
        &[
            "mutator.questions.choice_fill",
            "mutator.questions.choice_hover",
        ],
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: None,
    error: Some("mutator.questions.sheet_failure"),
    success: Some("mutator.questions.answered"),
    accent: "mutator.transcript.answer_field_ring",
}];
