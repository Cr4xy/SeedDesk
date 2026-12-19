//! The Merge Manager's panel.

use super::super::readability::{Pair, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerPalette {
    /// An entry row's identity line when its work failed.
    pub failed: Color,
    /// An entry row's identity line when its work succeeded.
    pub succeeded: Color,
    /// An entry row's identity line while its work is still running.
    pub running: Color,
    /// An entry row's identity line when it has no outcome to report.
    pub no_outcome: Color,
    /// The merge-manager view's heading, or the opened entry's name.
    pub title: Color,
    /// The line under the merge-manager view's heading.
    pub hint: Color,
    pub event_row_hover: Color,
    pub event_row: Color,
    pub event_title: Color,
    /// The newest line of an entry, quieter than its name.
    pub event_tail: Color,
    pub empty: Color,
    /// Quiet surface colour, never a warning colour (running build/test is ordinary work).
    pub stop_card: Color,
    pub stop_card_title: Color,
    /// What stopping costs, under the stop card's heading.
    pub stop_card_detail: Color,
    pub stop: Color,
    /// Labels on the stop control and the repair decision buttons.
    pub button_label: Color,
    /// The card asking for a decision on a stopped automatic repair.
    pub decision_card: Color,
    pub decision_card_title: Color,
    /// The changed paths under the repair decision card's heading.
    pub decision_card_detail: Color,
    pub accept_unreviewed: Color,
    pub reading_pane: Color,
    /// The text of an opened entry in the reading pane.
    pub detail: Color,
    /// The note that newer output waits below a held reading pane.
    pub newer_output: Color,
}

impl ManagerPalette {
    pub const ORIGINAL: Self = Self {
        failed: Color::rgb(226, 122, 128),
        succeeded: Color::rgb(102, 202, 151),
        running: Color::rgb(231, 179, 92),
        no_outcome: Color::rgb(122, 129, 146),
        title: Color::rgb(230, 232, 239),
        hint: Color::rgb(133, 139, 155),
        event_row_hover: Color::rgb(21, 24, 35),
        event_row: Color::rgb(22, 24, 33),
        event_title: Color::rgb(214, 218, 229),
        event_tail: Color::rgb(140, 146, 162),
        empty: Color::rgb(145, 150, 165),
        stop_card: Color::rgb(29, 32, 41),
        stop_card_title: Color::rgb(214, 218, 229),
        stop_card_detail: Color::rgb(140, 146, 162),
        stop: Color::rgb(52, 58, 74),
        button_label: Color::rgb(250, 250, 252),
        decision_card: Color::rgb(55, 31, 36),
        decision_card_title: Color::rgb(247, 208, 211),
        decision_card_detail: Color::rgb(194, 161, 166),
        accept_unreviewed: Color::rgb(174, 75, 84),
        reading_pane: Color::rgb(29, 32, 41),
        detail: Color::rgb(210, 214, 226),
        newer_output: Color::rgb(170, 175, 190),
    };
}

/// The text sizes of the Merge Manager's panel, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerTypography {
    /// The text of an opened entry in the reading pane.
    pub detail: f32,
    /// The merge-manager view's heading, or the opened entry's name.
    pub title: f32,
    pub hint: f32,
    /// The small identity line at the top of an entry row.
    pub event_identity: f32,
    pub event_title: f32,
    /// The newest line of an entry, drawn after its name.
    pub event_tail: f32,
    pub empty: f32,
    /// The heading of the stop and repair decision cards.
    pub card_title: f32,
    /// The sentence under a stop or repair decision card's heading.
    pub card_detail: f32,
    /// Labels on the stop control and the repair decision buttons.
    pub button_label: f32,
    pub back_label: f32,
}

impl ManagerTypography {
    pub const ORIGINAL: Self = Self {
        detail: 13.0,
        title: 18.0,
        hint: 12.0,
        event_identity: 10.0,
        event_title: 12.0,
        event_tail: 12.0,
        empty: 14.0,
        card_title: 15.0,
        card_detail: 12.0,
        button_label: 12.0,
        back_label: 13.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the Merge
/// Manager's panel.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerShape {
    pub event_row: i32,
    /// The corner of the stop control and the repair decision buttons.
    pub button: i32,
    pub back: i32,
    /// The corner of the stop and repair decision cards above the list.
    pub card: i32,
    pub reading_pane: i32,
}

impl ManagerShape {
    pub const ORIGINAL: Self = Self {
        event_row: 9,
        button: 8,
        back: 9,
        card: 12,
        reading_pane: 10,
    };
}

/// The layout distances of the Merge Manager's panel, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ManagerSpacing {
    pub decision_height: i32,
    /// The buttons along the foot of the manager's decision and stop cards.
    pub decision_button_height: i32,
    pub stop_height: i32,
    pub event_row_height: i32,
    pub back_width: i32,
    pub back_height: i32,
    pub detail_line_height: i32,
}

impl ManagerSpacing {
    pub const ORIGINAL: Self = Self {
        decision_height: 126,
        decision_button_height: 34,
        stop_height: 108,
        event_row_height: 37,
        back_width: 92,
        back_height: 28,
        detail_line_height: 19,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.manager.title", "mutator.window.background"),
    Pair::text("mutator.manager.hint", "mutator.window.background"),
    Pair::text("mutator.manager.empty", "mutator.window.background"),
    Pair::text("mutator.manager.failed", "mutator.manager.event_row"),
    Pair::text("mutator.manager.succeeded", "mutator.manager.event_row"),
    Pair::text("mutator.manager.running", "mutator.manager.event_row"),
    Pair::text("mutator.manager.no_outcome", "mutator.manager.event_row"),
    Pair::text("mutator.manager.event_title", "mutator.manager.event_row"),
    Pair::text("mutator.manager.event_tail", "mutator.manager.event_row"),
    Pair::text("mutator.manager.failed", "mutator.manager.event_row_hover"),
    Pair::text(
        "mutator.manager.succeeded",
        "mutator.manager.event_row_hover",
    ),
    Pair::text("mutator.manager.running", "mutator.manager.event_row_hover"),
    Pair::text(
        "mutator.manager.no_outcome",
        "mutator.manager.event_row_hover",
    ),
    Pair::text(
        "mutator.manager.event_title",
        "mutator.manager.event_row_hover",
    ),
    Pair::text(
        "mutator.manager.event_tail",
        "mutator.manager.event_row_hover",
    ),
    Pair::text(
        "mutator.manager.stop_card_title",
        "mutator.manager.stop_card",
    ),
    Pair::text(
        "mutator.manager.stop_card_detail",
        "mutator.manager.stop_card",
    ),
    Pair::text("mutator.manager.button_label", "mutator.manager.stop"),
    Pair::text(
        "mutator.manager.decision_card_title",
        "mutator.manager.decision_card",
    ),
    Pair::text(
        "mutator.manager.decision_card_detail",
        "mutator.manager.decision_card",
    ),
    Pair::text(
        "mutator.manager.button_label",
        "mutator.manager.accept_unreviewed",
    ),
    Pair::text("mutator.manager.button_label", "mutator.button.action"),
    Pair::text("mutator.manager.button_label", "mutator.header.changes"),
    Pair::text("mutator.manager.detail", "mutator.manager.reading_pane"),
    Pair::text(
        "mutator.manager.newer_output",
        "mutator.manager.reading_pane",
    ),
    Pair::text("mutator.manager.detail", "mutator.window.selection"),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: None,
    error: Some("mutator.manager.failed"),
    success: Some("mutator.manager.succeeded"),
    accent: "mutator.window.focus_ring",
}];
