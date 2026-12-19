//! The colours that say how work stands, wherever the window shows it: live,
//! landed, ready, failed, held up or wanting attention.

use super::super::readability::{Distinct, Pair, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StatusPalette {
    /// Live work anywhere in the window: a running agent or gate, a mixed chat.
    pub running: Color,
    pub gate_running_bubble: Color,
    pub gate_succeeded_bubble: Color,
    pub gate_warning_bubble: Color,
    pub attention: Color,
    /// Work that both passed and failed on the same commit: an orange Release
    /// Gate card, between `attention` and `failed`.
    pub mixed: Color,
    /// Landed work: the canon badge, a passed gate, verified steps.
    pub landed: Color,
    /// The status line of a chat whose agent has finished everything it queued.
    pub ready: Color,
    pub failed: Color,
    /// A chat's status line while it is stalled, offline, or held by a limit.
    pub held_up: Color,
}

impl StatusPalette {
    pub const ORIGINAL: Self = Self {
        running: Color::rgb(179, 157, 255),
        gate_running_bubble: Color::rgb(48, 42, 72),
        gate_succeeded_bubble: Color::rgb(30, 61, 49),
        gate_warning_bubble: Color::rgb(72, 54, 25),
        attention: Color::rgb(239, 184, 79),
        mixed: Color::rgb(255, 122, 31),
        landed: Color::rgb(102, 202, 151),
        ready: Color::rgb(101, 211, 151),
        failed: Color::rgb(242, 111, 123),
        held_up: Color::rgb(242, 183, 97),
    };
}

pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.status.running", "mutator.header.fill"),
    Pair::text("mutator.status.ready", "mutator.header.fill"),
    Pair::text("mutator.status.failed", "mutator.header.fill"),
    Pair::text("mutator.status.held_up", "mutator.header.fill"),
    Pair::text("mutator.status.attention", "mutator.header.fill"),
    // A gate's speaker label over its bubble, and its rail mark, on the conversation
    Pair::text("mutator.status.running", "mutator.window.background"),
    Pair::text("mutator.status.landed", "mutator.window.background"),
    Pair::text("mutator.status.attention", "mutator.window.background"),
    Pair::text("mutator.status.running", "mutator.window.pane_fill"),
    Pair::text("mutator.status.landed", "mutator.window.pane_fill"),
    Pair::text("mutator.status.attention", "mutator.window.pane_fill"),
    Pair::text("mutator.status.running", "mutator.plan.card"),
    Pair::text("mutator.status.attention", "mutator.plan.card"),
    Pair::text("mutator.status.landed", "mutator.plan.card"),
    Pair::mark("mutator.status.landed", "mutator.plan.track"),
    // The Flake Gate card: a check's standing, and the Sign off controls
    Pair::text("mutator.status.landed", "mutator.card.fill"),
    Pair::text("mutator.status.attention", "mutator.card.fill"),
    Pair::text(
        "mutator.status.landed",
        "mutator.overlays.flake_gate_row_hover",
    ),
    Pair::text(
        "mutator.status.attention",
        "mutator.overlays.flake_gate_row_hover",
    ),
    Pair::text("mutator.status.attention", "mutator.card.edge"),
    Pair::mark("mutator.status.running", "mutator.sidebar.row_fill"),
    Pair::mark("mutator.status.ready", "mutator.sidebar.row_fill"),
    Pair::mark("mutator.status.failed", "mutator.sidebar.row_fill"),
    Pair::mark("mutator.status.held_up", "mutator.sidebar.row_fill"),
    Pair::mark("mutator.status.attention", "mutator.sidebar.row_fill"),
    Pair::mark("mutator.status.landed", "mutator.sidebar.row_fill"),
    Pair::mark("mutator.status.running", "mutator.sidebar.row_selected"),
    Pair::mark("mutator.status.ready", "mutator.sidebar.row_selected"),
    Pair::mark("mutator.status.failed", "mutator.sidebar.row_selected"),
    Pair::mark("mutator.status.held_up", "mutator.sidebar.row_selected"),
    Pair::mark("mutator.status.attention", "mutator.sidebar.row_selected"),
    Pair::mark("mutator.status.landed", "mutator.sidebar.row_selected"),
    Pair::mark("mutator.status.running", "mutator.sidebar.row_carried"),
    Pair::mark("mutator.status.ready", "mutator.sidebar.row_carried"),
    Pair::mark("mutator.status.failed", "mutator.sidebar.row_carried"),
    Pair::mark("mutator.status.held_up", "mutator.sidebar.row_carried"),
    Pair::mark("mutator.status.attention", "mutator.sidebar.row_carried"),
    Pair::mark("mutator.status.landed", "mutator.sidebar.row_carried"),
    Pair::mark("mutator.status.running", "mutator.sidebar.flake_gate_track"),
    Pair::mark("mutator.status.running", "mutator.window.pane_title_fill"),
    Pair::mark("mutator.status.ready", "mutator.window.pane_title_fill"),
    Pair::mark("mutator.status.failed", "mutator.window.pane_title_fill"),
    Pair::mark("mutator.status.held_up", "mutator.window.pane_title_fill"),
    Pair::mark("mutator.status.attention", "mutator.window.pane_title_fill"),
    Pair::mark("mutator.status.running", "mutator.window.pane_title_hover"),
    Pair::mark("mutator.status.ready", "mutator.window.pane_title_hover"),
    Pair::mark("mutator.status.failed", "mutator.window.pane_title_hover"),
    Pair::mark("mutator.status.held_up", "mutator.window.pane_title_hover"),
    Pair::mark(
        "mutator.status.attention",
        "mutator.window.pane_title_hover",
    ),
    // The signs on a chat row's card
    Pair::mark("mutator.status.running", "mutator.menu.fill"),
    Pair::mark("mutator.status.ready", "mutator.menu.fill"),
    Pair::mark("mutator.status.failed", "mutator.menu.fill"),
    Pair::mark("mutator.status.held_up", "mutator.menu.fill"),
    Pair::mark("mutator.status.attention", "mutator.menu.fill"),
    Pair::mark("mutator.status.landed", "mutator.menu.fill"),
    Pair::mark("mutator.status.landed", "mutator.sidebar.flake_gate_track"),
    // A Release Gate card's colour: its edge, its bar, the disc beside its
    // name and the marks of its run strip, drawn on the card, and the key to
    // those marks, drawn beside the page's title
    Pair::mark("mutator.status.landed", "mutator.flake_hunt.heading_band"),
    Pair::mark(
        "mutator.status.attention",
        "mutator.flake_hunt.heading_band",
    ),
    Pair::mark("mutator.status.mixed", "mutator.flake_hunt.heading_band"),
    Pair::mark("mutator.status.failed", "mutator.flake_hunt.heading_band"),
    Pair::mark("mutator.status.running", "mutator.flake_hunt.heading_band"),
    Pair::mark("mutator.status.mixed", "mutator.window.background"),
    Pair::mark("mutator.status.failed", "mutator.window.background"),
    Pair::mark(
        "mutator.flake_hunt.subdued",
        "mutator.flake_hunt.heading_band",
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: Some("mutator.status.attention"),
    error: Some("mutator.status.failed"),
    success: Some("mutator.status.landed"),
    accent: "mutator.sidebar.active_change",
}];

/// The status disc on a chat's row, whose colour is all that says what the
/// chat is doing there.
pub(in crate::appearance::theme) const DISTINCT: &[Distinct] = &[
    Distinct {
        meaning: "a chat row's status disc",
        roles: &[
            "mutator.status.running",
            "mutator.status.ready",
            "mutator.status.failed",
            "mutator.status.held_up",
            "mutator.transcript.status_idle",
        ],
    },
    // A check that never finished draws a hollow disc, which its shape tells
    // apart from every colour here.
    Distinct {
        meaning: "a Release Gate card's status",
        roles: &[
            "mutator.status.landed",
            "mutator.status.attention",
            "mutator.status.mixed",
            "mutator.status.failed",
            "mutator.status.running",
        ],
    },
];
