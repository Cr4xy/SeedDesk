//! The header across the top of the conversation: the chat's name and state,
//! its controls, the window controls and the status line.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderPalette {
    /// The VM control while no guest runs or is held.
    pub vm_off: Color,
    /// The VM control while a guest waits for a slot, boots or shuts down.
    pub vm_pending: Color,
    /// The VM control while a guest runs and the chat's tools reach it.
    pub vm_ready: Color,
    /// The VM control after the last request produced no guest.
    pub vm_failed: Color,
    /// The advisory strip under the candidate action, such as a large app
    /// payload.
    pub candidate_advisory: Color,
    pub candidate_advisory_label: Color,
    pub changes: Color,
    /// The Changes control while its list stands, and the Settings outline
    /// while its card stands.
    pub changes_open: Color,
    pub watch_vm: Color,
    pub settings_fill: Color,
    pub settings_border: Color,
    pub settings_open_fill: Color,
    pub settings_label: Color,
    pub settings_chevron: Color,
    /// The Point at control that starts the source-aware inspector.
    pub point: Color,
    /// The Stop control that ends the running agent's turn, and the lit close
    /// control.
    pub stop: Color,
    pub restart: Color,
    pub worktree_path: Color,
    /// The worktree path, and its underline, while the pointer rests on it.
    pub worktree_path_hover: Color,
    pub window_control_glyph: Color,
    /// The box behind minimize or maximize under the pointer.
    pub window_control_hover: Color,
    /// The candidate action that merges the chat's work: Approve & merge, Merge
    /// documentation.
    pub merge: Color,
    /// The Merge untested candidate action, merging an accepted commit without
    /// a preview.
    pub merge_untested: Color,
    pub merge_repair: Color,
    pub cancel_merge: Color,
    pub fill: Color,
    pub title: Color,
    pub manager_online: Color,
    pub manager_offline: Color,
    /// The status line naming an open page, or saying no chat is open.
    pub status_quiet: Color,
    pub selected_chats: Color,
    /// The label on the Restart SeedDesk control while it can act.
    pub restart_label: Color,
    /// The Point at control while the inspector is waiting for a press.
    pub pointing: Color,
    /// The label on the header's filled controls: Point at, Take Over, Changes,
    /// VM, Stop.
    pub button_label: Color,
    pub takeover: Color,
    /// The second header line on the merge manager and Settings pages.
    pub detail: Color,
    /// The workspace line under the title: account, branch, base and workspace
    /// state.
    pub workspace: Color,
    /// The notice band under the header that reports failures and refusals.
    pub notice: Color,
    pub notice_text: Color,
}

impl HeaderPalette {
    pub const ORIGINAL: Self = Self {
        vm_off: Color::rgb(58, 78, 70),
        vm_pending: Color::rgb(104, 92, 52),
        vm_ready: Color::rgb(55, 127, 95),
        vm_failed: Color::rgb(126, 66, 74),
        candidate_advisory: Color::rgb(126, 84, 23),
        candidate_advisory_label: Color::rgb(255, 220, 143),
        changes: Color::rgb(66, 84, 112),
        changes_open: Color::rgb(88, 112, 150),
        watch_vm: Color::rgb(48, 62, 90),
        settings_fill: Color::rgb(36, 40, 51),
        settings_border: Color::rgb(70, 77, 96),
        settings_open_fill: Color::rgb(45, 54, 74),
        settings_label: Color::rgb(222, 226, 236),
        settings_chevron: Color::rgb(160, 166, 182),
        point: Color::rgb(76, 111, 178),
        stop: Color::rgb(174, 88, 98),
        restart: Color::rgb(181, 66, 76),
        worktree_path: Color::rgb(165, 171, 188),
        worktree_path_hover: Color::rgb(214, 220, 236),
        window_control_glyph: Color::rgb(226, 228, 236),
        window_control_hover: Color::rgb(52, 57, 71),
        merge: Color::rgb(53, 127, 93),
        merge_untested: Color::rgb(163, 100, 0),
        merge_repair: Color::rgb(174, 88, 98),
        cancel_merge: Color::rgb(174, 88, 98),
        fill: Color::rgb(27, 30, 38),
        title: Color::rgb(242, 243, 247),
        manager_online: Color::rgb(102, 202, 151),
        manager_offline: Color::rgb(195, 107, 116),
        status_quiet: Color::rgb(145, 150, 165),
        selected_chats: Color::rgb(196, 201, 216),
        restart_label: Color::rgb(255, 244, 246),
        pointing: Color::rgb(55, 76, 117),
        button_label: Color::rgb(247, 248, 251),
        takeover: Color::rgb(63, 105, 104),
        detail: Color::rgb(172, 177, 191),
        workspace: Color::rgb(145, 150, 165),
        notice: Color::rgb(74, 34, 40),
        notice_text: Color::rgb(250, 190, 195),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.changes_open = accent.recolor(self.changes_open, Role::ActiveControl);
        self.point = accent.recolor(self.point, Role::ActiveControl);
    }
}

/// The text sizes of the header, in logical pixels at the designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderTypography {
    /// Test-only clearance between the window-control row and the title row.
    pub warning_clearance: f32,
    pub worktree_path: f32,
    pub status: f32,
    pub button: f32,
    pub title: f32,
    pub restart: f32,
    /// The second header line on the merge manager and Settings pages.
    pub detail: f32,
    pub workspace: f32,
    pub candidate_advisory: f32,
}

impl HeaderTypography {
    pub const ORIGINAL: Self = Self {
        warning_clearance: 16.0,
        worktree_path: 11.0,
        status: 14.0,
        button: 13.0,
        title: 25.0,
        restart: 12.5,
        detail: 13.0,
        workspace: 12.0,
        candidate_advisory: 11.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the header.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderShape {
    /// The header's wide controls: Point at, the candidate action, Changes, VM,
    /// Stop.
    pub button: i32,
    pub candidate_advisory: i32,
    /// The box a lit window control, the attention sign and the sound control
    /// stand in.
    pub window_control: i32,
    pub restart: i32,
}

impl HeaderShape {
    pub const ORIGINAL: Self = Self {
        button: 10,
        candidate_advisory: 7,
        window_control: 7,
        restart: 9,
    };
}

/// The layout distances of the header, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HeaderSpacing {
    pub height: i32,
    /// The width of the candidate action control.
    pub action_width: i32,
    /// The height of the header's controls.
    pub action_height: i32,
    /// How far below the window's top edge the header's controls stand.
    pub action_top: i32,
    pub candidate_advisory_height: i32,
    pub changes_width: i32,
    /// The width of the Stop control, narrower for its one-word label.
    pub stop_width: i32,
    pub vm_width: i32,
    pub watch_vm_width: i32,
    pub settings_width: i32,
    pub point_width: i32,
    pub takeover_width: i32,
    pub restart_width: i32,
    pub restart_height: i32,
    pub restart_top: i32,
    /// Where the status begins right of the window's name, and the restart
    /// control's leftmost reach.
    pub status_left: i32,
    pub title_baseline: i32,
    pub worktree_path_baseline: i32,
    pub worktree_path_hit_top: i32,
    pub worktree_path_hit_height: i32,
}

impl HeaderSpacing {
    pub const ORIGINAL: Self = Self {
        height: 126,
        action_width: 146,
        action_height: 34,
        action_top: 78,
        candidate_advisory_height: 18,
        changes_width: 98,
        stop_width: 88,
        vm_width: 124,
        watch_vm_width: 104,
        settings_width: 108,
        point_width: 86,
        takeover_width: 112,
        restart_width: 152,
        restart_height: 28,
        restart_top: 36,
        status_left: 141,
        title_baseline: 47,
        worktree_path_baseline: 113,
        worktree_path_hit_top: 100,
        worktree_path_hit_height: 22,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::display("mutator.header.title", "mutator.header.fill"),
    Pair::text("mutator.header.manager_online", "mutator.header.fill"),
    Pair::text("mutator.header.manager_offline", "mutator.header.fill"),
    Pair::text("mutator.header.status_quiet", "mutator.header.fill"),
    Pair::text("mutator.header.selected_chats", "mutator.header.fill"),
    Pair::text("mutator.header.detail", "mutator.header.fill"),
    Pair::text("mutator.header.workspace", "mutator.header.fill"),
    Pair::text("mutator.header.worktree_path", "mutator.header.fill"),
    Pair::text("mutator.header.worktree_path_hover", "mutator.header.fill"),
    Pair::text("mutator.header.worktree_path", "mutator.window.selection"),
    Pair::text(
        "mutator.header.worktree_path_hover",
        "mutator.window.selection",
    ),
    Pair::text("mutator.header.button_label", "mutator.header.point"),
    Pair::text("mutator.header.button_label", "mutator.header.pointing"),
    Pair::text("mutator.header.button_label", "mutator.header.takeover"),
    Pair::text("mutator.header.button_label", "mutator.button.action"),
    Pair::text("mutator.header.button_label", "mutator.header.merge"),
    Pair::text(
        "mutator.header.button_label",
        "mutator.header.merge_untested",
    ),
    Pair::text("mutator.header.button_label", "mutator.header.merge_repair"),
    Pair::text("mutator.header.button_label", "mutator.header.cancel_merge"),
    Pair::text("mutator.header.button_label", "mutator.header.watch_vm"),
    Pair::text("mutator.header.button_label", "mutator.header.changes"),
    Pair::text("mutator.header.button_label", "mutator.header.changes_open"),
    Pair::text("mutator.header.button_label", "mutator.header.vm_off"),
    Pair::text("mutator.header.button_label", "mutator.header.vm_pending"),
    Pair::text("mutator.header.button_label", "mutator.header.vm_ready"),
    Pair::text("mutator.header.button_label", "mutator.header.vm_failed"),
    Pair::text("mutator.header.button_label", "mutator.header.stop"),
    Pair::text("mutator.header.restart_label", "mutator.header.restart"),
    Pair::text(
        "mutator.header.candidate_advisory_label",
        "mutator.header.candidate_advisory",
    ),
    Pair::selection("mutator.header.changes_open", "mutator.header.fill"),
    Pair::selection("mutator.header.pointing", "mutator.header.fill"),
    Pair::text(
        "mutator.header.settings_label",
        "mutator.header.settings_fill",
    ),
    Pair::text(
        "mutator.header.settings_label",
        "mutator.header.settings_open_fill",
    ),
    Pair::mark(
        "mutator.header.settings_chevron",
        "mutator.header.settings_fill",
    ),
    Pair::mark(
        "mutator.header.settings_chevron",
        "mutator.header.settings_open_fill",
    ),
    Pair::mark("mutator.header.window_control_glyph", "mutator.header.fill"),
    Pair::mark(
        "mutator.header.window_control_glyph",
        "mutator.header.window_control_hover",
    ),
    Pair::mark("mutator.header.window_control_glyph", "mutator.header.stop"),
    Pair::mark(
        "mutator.header.window_control_glyph",
        "mutator.review.header",
    ),
    Pair::mark(
        "mutator.header.window_control_glyph",
        "mutator.overlays.vm_screen_band",
    ),
    Pair::mark(
        "mutator.header.window_control_glyph",
        "mutator.sidebar.attention_sign_mark",
    ),
    Pair::mark("mutator.header.window_control_glyph", "mutator.card.veil")
        .over("mutator.header.fill"),
    Pair::mark(
        "mutator.header.window_control_glyph",
        "mutator.card.modal_veil",
    )
    .over("mutator.header.fill"),
    Pair::mark(
        "mutator.header.window_control_glyph",
        "mutator.dialogs.archive_veil",
    )
    .over("mutator.header.fill"),
    Pair::text("mutator.header.notice_text", "mutator.header.notice"),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[
    Status {
        warning: None,
        error: Some("mutator.header.manager_offline"),
        success: Some("mutator.header.manager_online"),
        accent: "mutator.sidebar.active_change",
    },
    Status {
        warning: Some("mutator.header.vm_pending"),
        error: Some("mutator.header.vm_failed"),
        success: Some("mutator.header.vm_ready"),
        accent: "mutator.sidebar.active_change",
    },
];
