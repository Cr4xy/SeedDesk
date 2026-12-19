//! The file review window and the card listing a chat's changed files.

use super::super::readability::{Pair, PairGroup, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewPalette {
    /// The status word of an added or untracked file on the changed-files card.
    pub file_added: Color,
    pub file_modified: Color,
    pub file_deleted: Color,
    /// The highlight behind the source line a review was opened at.
    pub target_line: Color,
    pub line_number: Color,
    pub added: Color,
    pub added_wash: Color,
    pub removed: Color,
    pub removed_wash: Color,
    pub hunk: Color,
    /// A diff's header rows about the comparison: diff, index and file names.
    pub diff_meta: Color,
    pub split_divider: Color,
    /// The wash behind a side-by-side half where that file has no line.
    pub split_absent: Color,
    /// The diff window's control that turns it between unified and
    /// side-by-side.
    pub view_toggle: Color,
    pub view_toggle_hover: Color,
    /// The line under a file on a coordinator's card naming who wrote it.
    pub changed_files_writers: Color,
    /// That writers line where an untrusted model wrote part of the file.
    pub changed_files_untrusted_writers: Color,
    pub view_toggle_text: Color,
    pub header: Color,
    pub header_rule: Color,
    /// The file path written as the review window's title.
    pub title: Color,
    /// A failure written in the review window's detail line, such as a refused
    /// copy.
    pub failure: Color,
    pub detail: Color,
    /// The note at the window's foot while its text layout is prepared or
    /// failed.
    pub layout_note: Color,
    pub changed_files_heading: Color,
    pub changed_files_subtitle: Color,
    pub changed_files_path: Color,
    pub lines_added: Color,
    pub lines_removed: Color,
    /// The word standing in for line counts on a file with no lines.
    pub binary: Color,
    pub changed_files_row_hover: Color,
    /// The wash behind the changed-files row the keyboard stands on.
    pub changed_files_row_highlight: Color,
}

impl ReviewPalette {
    pub const ORIGINAL: Self = Self {
        file_added: Color::rgb(120, 194, 138),
        file_modified: Color::rgb(214, 178, 106),
        file_deleted: Color::rgb(239, 146, 150),
        target_line: Color::rgb(47, 58, 86),
        line_number: Color::rgb(142, 150, 168),
        added: Color::rgb(150, 222, 160),
        added_wash: Color::rgb(28, 52, 36),
        removed: Color::rgb(240, 150, 152),
        removed_wash: Color::rgb(58, 32, 36),
        hunk: Color::rgb(160, 168, 232),
        diff_meta: Color::rgb(164, 171, 189),
        split_divider: Color::rgb(48, 51, 62),
        split_absent: Color::rgb(26, 28, 34),
        view_toggle: Color::rgb(66, 84, 112),
        view_toggle_hover: Color::rgb(87, 111, 149),
        changed_files_writers: Color::rgb(166, 171, 186),
        changed_files_untrusted_writers: Color::rgb(236, 178, 92),
        view_toggle_text: Color::rgb(238, 241, 247),
        header: Color::rgb(26, 29, 37),
        header_rule: Color::rgb(48, 51, 62),
        title: Color::rgb(242, 243, 247),
        failure: Color::rgb(250, 190, 195),
        detail: Color::rgb(142, 148, 164),
        layout_note: Color::rgb(180, 186, 204),
        changed_files_heading: Color::rgb(242, 243, 247),
        changed_files_subtitle: Color::rgb(166, 171, 187),
        changed_files_path: Color::rgb(226, 229, 238),
        lines_added: Color::rgb(120, 194, 138),
        lines_removed: Color::rgb(239, 146, 150),
        binary: Color::rgb(166, 171, 186),
        changed_files_row_hover: Color::rgb(52, 58, 74),
        changed_files_row_highlight: Color::rgb(59, 63, 77),
    };
}

/// The text sizes of the file review and the changed-file card, in logical
/// pixels at the designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewTypography {
    pub view_toggle: f32,
    pub title: f32,
    pub detail: f32,
    pub changed_files_path: f32,
    pub changed_files_writers: f32,
}

impl ReviewTypography {
    pub const ORIGINAL: Self = Self {
        view_toggle: 12.0,
        title: 16.0,
        detail: 12.0,
        changed_files_path: 13.0,
        changed_files_writers: 12.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the file
/// review and the changed-file card.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewShape {
    pub view_toggle: i32,
    pub changed_files_row: i32,
}

impl ReviewShape {
    pub const ORIGINAL: Self = Self {
        view_toggle: 9,
        changed_files_row: 8,
    };
}

/// The layout distances of the file review and the changed-file card, in
/// logical pixels at the designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewSpacing {
    pub header_height: i32,
    pub row_height: i32,
    /// The baseline of a review row, below the row's top.
    pub row_baseline: i32,
    /// The column a source review's code starts at, clear of its line numbers.
    pub code_left: i32,
    /// The right edge of a unified diff's old-file line numbers.
    pub diff_old_right: i32,
    /// The right edge of a unified diff's new-file line numbers.
    pub diff_new_right: i32,
    /// The column a unified diff's text starts at, clear of both gutters.
    pub diff_code_left: i32,
    /// The right edge of the line numbers in each side-by-side half.
    pub split_number_right: i32,
    pub split_code_left: i32,
    pub view_toggle_width: i32,
    /// The baseline of the changed-files card's heading, below the card's top.
    pub changed_files_heading_baseline: i32,
    pub changed_files_subtitle_baseline: i32,
    /// The row the changed-files card's heading and subtitle are divided at.
    pub changed_files_heading_bottom: i32,
    pub changed_files_status_width: i32,
    pub changed_files_counts_width: i32,
}

impl ReviewSpacing {
    pub const ORIGINAL: Self = Self {
        header_height: 78,
        row_height: 22,
        row_baseline: 16,
        code_left: 88,
        diff_old_right: 58,
        diff_new_right: 112,
        diff_code_left: 130,
        split_number_right: 44,
        split_code_left: 56,
        view_toggle_width: 104,
        changed_files_heading_baseline: 46,
        changed_files_subtitle_baseline: 72,
        changed_files_heading_bottom: 59,
        changed_files_status_width: 92,
        changed_files_counts_width: 116,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.review.title", "mutator.review.header"),
    Pair::text("mutator.review.detail", "mutator.review.header"),
    Pair::text("mutator.review.failure", "mutator.review.header"),
    Pair::text(
        "mutator.review.view_toggle_text",
        "mutator.review.view_toggle",
    ),
    Pair::text(
        "mutator.review.view_toggle_text",
        "mutator.review.view_toggle_hover",
    ),
    Pair::selection("mutator.review.target_line", "mutator.window.background"),
    Pair::text("mutator.review.added", "mutator.review.added_wash"),
    Pair::text("mutator.review.removed", "mutator.review.removed_wash"),
    Pair::text("mutator.review.added", "mutator.window.selection"),
    Pair::text("mutator.review.removed", "mutator.window.selection"),
    Pair::text("mutator.review.layout_note", "mutator.window.background"),
    Pair::selection(
        "mutator.review.changed_files_row_highlight",
        "mutator.card.fill",
    ),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::text(
        &["mutator.review.line_number"],
        &[
            "mutator.window.background",
            "mutator.review.added_wash",
            "mutator.review.removed_wash",
        ],
    ),
    PairGroup::text(
        &["mutator.review.hunk", "mutator.review.diff_meta"],
        &["mutator.window.background", "mutator.window.selection"],
    ),
    PairGroup::text(
        &[
            "mutator.review.changed_files_heading",
            "mutator.review.changed_files_subtitle",
        ],
        &["mutator.card.fill", "mutator.window.selection"],
    ),
    PairGroup::text(
        &[
            "mutator.review.file_added",
            "mutator.review.file_modified",
            "mutator.review.file_deleted",
            "mutator.review.changed_files_path",
            "mutator.review.lines_added",
            "mutator.review.lines_removed",
            "mutator.review.binary",
            "mutator.review.changed_files_writers",
            "mutator.review.changed_files_untrusted_writers",
        ],
        &[
            "mutator.card.fill",
            "mutator.review.changed_files_row_hover",
            "mutator.review.changed_files_row_highlight",
            "mutator.window.selection",
        ],
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: Some("mutator.review.file_modified"),
    error: Some("mutator.review.file_deleted"),
    success: Some("mutator.review.file_added"),
    accent: "mutator.sidebar.active_change",
}];
