//! The Test Jobs overview and catalog.

use super::super::super::Role;
use super::super::readability::{Distinct, Pair, PairGroup, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestJobsPalette {
    pub text: Color,
    /// Secondary text: captions, notes, column titles and unmeasured figures.
    pub muted: Color,
    /// Links, the sorted column, meters and section headings.
    pub link: Color,
    /// The face of tiles, cards and alternate row stripes.
    pub surface: Color,
    /// An inactive tab, a job chip and a ready cell.
    pub raised: Color,
    /// Meter and bar tracks, a closed queue's outline, the header rule and
    /// group tags.
    pub track: Color,
    /// Jobs running now, and passed jobs on a card's progress.
    pub running: Color,
    /// A running job's meter once it outlasts its usual time.
    pub overrun: Color,
    /// Failed jobs, files without an entry and the Priority tag.
    pub failed: Color,
    pub kind_build: Color,
    pub kind_tests: Color,
    pub kind_vm: Color,
    pub kind_check: Color,
    pub kind_format: Color,
    pub kind_other: Color,
    pub active_tab: Color,
    pub active_tab_label: Color,
    pub description: Color,
    pub high_priority_label: Color,
    pub side_queue_label: Color,
    pub feed_merge_manager: Color,
    pub feed_chat: Color,
    pub first_place: Color,
    pub cell_running: Color,
    /// The job cell offered to the pool next.
    pub cell_next: Color,
    /// A job cell that waits for a job it needs.
    pub cell_waiting: Color,
    /// A job cell whose job another gate runs.
    pub cell_elsewhere: Color,
    pub cell_elsewhere_text: Color,
    /// A declared job's share bar in a column the table is not sorted by.
    pub meter: Color,
}

impl TestJobsPalette {
    pub const ORIGINAL: Self = Self {
        text: Color::rgb(226, 229, 239),
        muted: Color::rgb(150, 158, 176),
        link: Color::rgb(144, 181, 245),
        surface: Color::rgb(30, 33, 43),
        raised: Color::rgb(40, 45, 58),
        track: Color::rgb(46, 51, 66),
        running: Color::rgb(92, 196, 132),
        overrun: Color::rgb(232, 168, 82),
        failed: Color::rgb(228, 104, 104),
        kind_build: Color::rgb(222, 168, 84),
        kind_tests: Color::rgb(102, 160, 242),
        kind_vm: Color::rgb(184, 132, 238),
        kind_check: Color::rgb(84, 196, 176),
        kind_format: Color::rgb(160, 166, 182),
        kind_other: Color::rgb(150, 156, 170),
        active_tab: Color::rgb(74, 100, 188),
        active_tab_label: Color::rgb(244, 246, 252),
        description: Color::rgb(196, 202, 216),
        high_priority_label: Color::rgb(250, 214, 214),
        side_queue_label: Color::rgb(214, 236, 250),
        feed_merge_manager: Color::rgb(82, 188, 196),
        feed_chat: Color::rgb(150, 140, 230),
        first_place: Color::rgb(71, 97, 185),
        cell_running: Color::rgb(34, 66, 52),
        cell_next: Color::rgb(48, 62, 104),
        cell_waiting: Color::rgb(35, 38, 48),
        cell_elsewhere: Color::rgb(21, 23, 33),
        cell_elsewhere_text: Color::rgb(120, 128, 146),
        meter: Color::rgb(111, 124, 153),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.active_tab = accent.recolor(self.active_tab, Role::ActiveControl);
        self.first_place = accent.recolor(self.first_place, Role::ActiveControl);
        self.cell_running = accent.recolor(self.cell_running, Role::Selection);
        self.cell_next = accent.recolor(self.cell_next, Role::ActiveControl);
        self.link = accent.recolor(self.link, Role::Accent);
    }
}

/// The text sizes of the Test Jobs overview, in logical pixels at the designed
/// text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestJobsTypography {
    pub tile_value: f32,
    pub text: f32,
    pub detail: f32,
    pub tag: f32,
    pub title: f32,
    pub compact_tile_value: f32,
    pub compact_tile_caption: f32,
    /// The line on a requester's card saying why its next job waits.
    pub card_status: f32,
    /// The arrow into the queue that takes a closed queue's water.
    pub queue_arrow: f32,
    pub queue_name: f32,
    pub card_name: f32,
    /// A job's name in a cell, and the count of cells left out.
    pub cell: f32,
    pub next_label: f32,
    pub description: f32,
    pub chip: f32,
    pub section: f32,
    pub definition_title: f32,
}

impl TestJobsTypography {
    pub const ORIGINAL: Self = Self {
        tile_value: 22.0,
        text: 14.0,
        detail: 12.0,
        tag: 11.0,
        title: 21.0,
        compact_tile_value: 15.0,
        compact_tile_caption: 11.0,
        card_status: 13.0,
        queue_arrow: 24.0,
        queue_name: 15.0,
        card_name: 15.0,
        cell: 13.0,
        next_label: 11.0,
        description: 13.0,
        chip: 13.0,
        section: 17.0,
        definition_title: 15.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the Test Jobs
/// overview.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestJobsShape {
    pub tile: i32,
    pub tab: i32,
    pub card: i32,
    /// The corner of the stripe behind alternate table rows.
    pub stripe: i32,
    pub legend_chip: i32,
    /// The corner of the bar along a feeding queue's side.
    pub feed_bar: i32,
    pub side_queue_underline: i32,
    pub card_progress: i32,
    pub cell: i32,
    pub chip: i32,
}

impl TestJobsShape {
    pub const ORIGINAL: Self = Self {
        tile: 10,
        tab: 8,
        card: 10,
        stripe: 6,
        legend_chip: 4,
        feed_bar: 3,
        side_queue_underline: 1,
        card_progress: 3,
        cell: 6,
        chip: 6,
    };
}

/// The layout distances of the Test Jobs overview, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TestJobsSpacing {
    /// How far text stands inside a row, card or column.
    pub content_inset: i32,
    pub tile_inset: i32,
}

impl TestJobsSpacing {
    pub const ORIGINAL: Self = Self {
        content_inset: 12,
        tile_inset: 14,
    };
}

const JOB_KINDS: &[&str] = &[
    "mutator.test_jobs.kind_build",
    "mutator.test_jobs.kind_tests",
    "mutator.test_jobs.kind_vm",
    "mutator.test_jobs.kind_check",
    "mutator.test_jobs.kind_format",
    "mutator.test_jobs.kind_other",
];

pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.test_jobs.description", "mutator.test_jobs.surface"),
    Pair::selection("mutator.test_jobs.active_tab", "mutator.window.background"),
    Pair::text(
        "mutator.test_jobs.active_tab_label",
        "mutator.test_jobs.active_tab",
    ),
    Pair::text("mutator.test_jobs.link", "mutator.test_jobs.cell_next"),
    Pair::text(
        "mutator.test_jobs.cell_elsewhere_text",
        "mutator.test_jobs.cell_elsewhere",
    ),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::text(
        &[
            "mutator.test_jobs.text",
            "mutator.test_jobs.muted",
            "mutator.test_jobs.link",
            "mutator.test_jobs.failed",
        ],
        &["mutator.window.background", "mutator.test_jobs.surface"],
    ),
    PairGroup::mark(
        &["mutator.test_jobs.running"],
        &[
            "mutator.window.background",
            "mutator.test_jobs.surface",
            "mutator.test_jobs.track",
            "mutator.test_jobs.cell_running",
        ],
    ),
    PairGroup::text(
        &["mutator.test_jobs.text"],
        &[
            "mutator.test_jobs.raised",
            "mutator.test_jobs.track",
            "mutator.test_jobs.first_place",
            "mutator.test_jobs.cell_running",
            "mutator.test_jobs.cell_next",
        ],
    ),
    PairGroup::text(
        &["mutator.test_jobs.muted"],
        &["mutator.test_jobs.track", "mutator.test_jobs.cell_waiting"],
    ),
    PairGroup::mark(
        &["mutator.test_jobs.link"],
        &["mutator.test_jobs.raised", "mutator.test_jobs.track"],
    ),
    PairGroup::mark(
        &[
            "mutator.test_jobs.overrun",
            "mutator.test_jobs.meter",
            "mutator.test_jobs.failed",
        ],
        &["mutator.test_jobs.track"],
    ),
    PairGroup::mark(
        JOB_KINDS,
        &[
            "mutator.window.background",
            "mutator.test_jobs.raised",
            "mutator.test_jobs.track",
            "mutator.test_jobs.cell_running",
            "mutator.test_jobs.cell_next",
            "mutator.test_jobs.cell_waiting",
            "mutator.test_jobs.cell_elsewhere",
        ],
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: Some("mutator.test_jobs.overrun"),
    error: Some("mutator.test_jobs.failed"),
    success: Some("mutator.test_jobs.running"),
    accent: "mutator.test_jobs.link",
}];

/// The kinds of job, whose dot is all that says a cell's kind on the Test
/// Jobs page; the catch-all `kind_other` shares a quiet grey with
/// formatting.
pub(in crate::appearance::theme) const DISTINCT: &[Distinct] = &[Distinct {
    meaning: "the kinds of test job",
    roles: &[
        "mutator.test_jobs.kind_build",
        "mutator.test_jobs.kind_tests",
        "mutator.test_jobs.kind_vm",
        "mutator.test_jobs.kind_check",
        "mutator.test_jobs.kind_format",
    ],
}];
