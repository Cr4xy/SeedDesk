//! The sidebar: the creation buttons, the chat list and its rows, menus,
//! glyphs, usage meters and the lines that tie chats together.

use super::super::super::Role;
use super::super::readability::{Distinct, Pair, PairGroup, Shown, Status};
use super::super::{AccentRoles, Color};
use super::Fraction;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarPalette {
    /// The Release Gate's sidebar row while its page is open.
    pub row_selected: Color,
    /// The Release Gate's sidebar row.
    pub row_fill: Color,
    /// The Release Gate's name on its sidebar row while its page is open.
    pub row_title_selected: Color,
    /// The Release Gate's name on its sidebar row.
    pub row_title: Color,
    /// The words under the name on the Release Gate's sidebar row.
    pub manager_row_status: Color,
    /// The title bar's attention sign while chats wait for their person.
    pub attention_sign: Color,
    /// The exclamation mark and slash gap cut into the title bar's attention
    /// sign.
    pub attention_sign_mark: Color,
    /// The title bar's attention sign while no chat is waiting.
    pub attention_sign_quiet: Color,
    /// The sign on an archived chat row whose workspace still exists.
    pub archived_workspace_warning: Color,
    /// The sign on a chat row owing its person a trusted decision.
    pub pending_confirmation: Color,
    /// The mark cut into a chat row's attention sign and merge badge.
    pub chat_sign_ink: Color,
    /// Badge and word of a chat whose proposal is merged but not landed.
    pub merged: Color,
    /// Badge and word of a chat whose approved proposal waits with the merge
    /// manager.
    pub queued: Color,
    /// Badge and word of a chat whose proposal came back for it to reconcile.
    pub conflict: Color,
    /// Badge and word of a chat whose change the desktop is running now.
    pub active_change: Color,
    /// The glyph of a chat in coordinator mode, and the tree guides it hangs.
    pub chat_coordinator: Color,
    /// The glyph of a chat in auto merge mode.
    pub chat_auto_merge: Color,
    /// The glyph of a child chat the person took over.
    pub chat_taken_over: Color,
    /// The exclamation mark of a merge repair decision waiting for a person.
    pub manager_row_decision: Color,
    /// The Flake hunt button's disc while the hunt runs.
    pub flake_hunt_running: Color,
    /// The Flake hunt button's disc while the hunt is stopped.
    pub flake_hunt_idle: Color,
    /// The Merge Manager button's disc while the manager is online.
    pub merge_manager_online: Color,
    /// The Merge Manager button's disc while the manager is offline.
    pub merge_manager_offline: Color,
    /// A chat row lifted while a drag carries it.
    pub row_carried: Color,
    /// The nearest card peeking out behind a carried stack of chats.
    pub carried_stack_near: Color,
    /// The farther card peeking out behind a carried stack of chats.
    pub carried_stack_far: Color,
    pub carried_stack_count_text: Color,
    /// The hover control that archives or restores a chat row.
    pub row_button: Color,
    /// The symbol on a chat row's archive or restore control.
    pub row_button_glyph: Color,
    pub archive_count: Color,
    /// The outline of the Archive row's workspace filter while it is on.
    pub archive_filter_edge_on: Color,
    /// The outline of the Archive row's workspace filter while it is off.
    pub archive_filter_edge: Color,
    /// The face of the Archive row's workspace filter while it is on.
    pub archive_filter_fill_on: Color,
    /// The face of the Archive row's workspace filter while it is off.
    pub archive_filter_fill: Color,
    /// The exclamation mark on the workspace filter while it is on.
    pub archive_filter_mark_on: Color,
    /// The word on the Archive row's workspace filter while it is on.
    pub archive_filter_label_on: Color,
    /// The word on the Archive row's workspace filter while it is off.
    pub archive_filter_label: Color,
    pub rename_placeholder: Color,
    pub rename_text: Color,
    /// The keys hint under a chat row's rename field.
    pub rename_hint: Color,
    /// The chat's title on the card a resting pointer raises beside a row.
    pub chat_row_card_title: Color,
    /// A chat row's figures, such as its cost and disk use.
    pub chat_figures: Color,
    /// Everything marking a Priority chat: its glyph and its row's tint.
    pub chat_high_priority: Color,
    /// Everything marking a chat in the side queue, such as its row's waves.
    pub chat_side_queue: Color,
    /// The unfilled track beneath a running Flake Gate's mark.
    pub flake_gate_track: Color,
    /// The monitor glyph of a chat holding a human-granted VM lab.
    pub chat_vm_access_icon: Color,
    pub divider: Color,
    /// The divider lit while the pointer reaches for it or drags it.
    pub divider_active: Color,
    /// The first of six group bracket colours, picked by the group's identity.
    pub group_1: Color,
    /// The second of six group bracket colours, picked by the group's identity.
    pub group_2: Color,
    /// The third of six group bracket colours, picked by the group's identity.
    pub group_3: Color,
    /// The fourth of six group bracket colours, picked by the group's identity.
    pub group_4: Color,
    /// The fifth of six group bracket colours, picked by the group's identity.
    pub group_5: Color,
    /// The sixth of six group bracket colours, picked by the group's identity.
    pub group_6: Color,
    /// The thread joining a chat to the chats it prepared.
    pub chat_lineage: Color,
    /// The thread joining a parked chat to the chats it waits for.
    pub chat_wait: Color,
    /// The wait thread toward a chat whose work has already landed.
    pub chat_wait_landed: Color,
    pub background: Color,
    /// The New Chat button while its model picker is open.
    pub new_chat_open: Color,
    pub new_chat: Color,
    pub new_chat_label: Color,
    /// The New App button while its picker is open.
    pub new_app_open: Color,
    pub new_app: Color,
    pub new_app_label: Color,
    /// The Harness wishlist or Test Jobs button while its panel is open.
    pub panel_button_open: Color,
    /// The Harness wishlist and Test Jobs buttons at rest.
    pub panel_button: Color,
    /// The labels of the Harness wishlist and Test Jobs buttons.
    pub panel_button_label: Color,
    pub archive_empty: Color,
    /// The empty slot in the list where dragged chats will drop.
    pub drop_slot: Color,
    /// The triangle that folds or shows the chats under a row.
    pub chat_tree_toggle: Color,
    pub usage_track: Color,
    /// Supplemental account facts beside a usage row's provider name.
    pub usage_account_fact: Color,
    /// The marker riding a usage meter toward its reset, and the hover card's
    /// shares.
    pub usage_reset_marker: Color,
    /// The meter of a usage share that lasts its window out, which the reset
    /// marker rides on.
    pub usage_ample: Color,
    /// The meter of a usage share running low, which the reset marker rides
    /// on.
    pub usage_low: Color,
    /// A usage share that lasts its window out, written: the row's headline
    /// and a submeter's share.
    pub usage_ample_text: Color,
    /// A usage share running low, written, and a stale reading's warning.
    pub usage_low_text: Color,
    /// A usage share spent faster than its window refills.
    pub usage_spent: Color,
    pub usage_hover_heading: Color,
    /// A window's name on the card a usage row raises on hover.
    pub usage_hover_label: Color,
    pub usage_divider: Color,
    /// A usage row's headline when no share was measured.
    pub usage_unmeasured: Color,
    /// A usage row's detail lines, such as which limit or window it meters.
    pub usage_detail: Color,
    /// The reason a usage row could not be read.
    pub usage_failure: Color,
    /// A submeter's name above its meter in a usage row.
    pub usage_submeter_label: Color,
    /// The reading on a squeezed usage row.
    pub usage_compact_line: Color,
    /// The New Chat and New App space warning while room runs low.
    pub workspace_space_low: Color,
    /// The new-chat space warning while a new chat would likely fill the disk.
    pub workspace_space_critical: Color,
}

impl SidebarPalette {
    pub const ORIGINAL: Self = Self {
        row_selected: Color::rgb(59, 53, 83),
        row_fill: Color::rgb(30, 33, 42),
        row_title_selected: Color::rgb(248, 248, 251),
        row_title: Color::rgb(190, 194, 205),
        manager_row_status: Color::rgb(155, 162, 179),
        attention_sign: Color::rgb(238, 197, 62),
        attention_sign_mark: Color::rgb(27, 30, 38),
        attention_sign_quiet: Color::rgb(112, 118, 134),
        archived_workspace_warning: Color::rgb(235, 82, 91),
        pending_confirmation: Color::rgb(255, 202, 72),
        chat_sign_ink: Color::rgb(24, 26, 33),
        merged: Color::rgb(82, 188, 196),
        queued: Color::rgb(229, 177, 82),
        conflict: Color::rgb(224, 104, 112),
        active_change: Color::rgb(108, 158, 245),
        chat_coordinator: Color::rgb(222, 128, 170),
        chat_auto_merge: Color::rgb(212, 138, 42),
        chat_taken_over: Color::rgb(186, 210, 84),
        manager_row_decision: Color::rgb(235, 82, 91),
        flake_hunt_running: Color::rgb(102, 202, 151),
        flake_hunt_idle: Color::rgb(84, 90, 106),
        merge_manager_online: Color::rgb(102, 202, 151),
        merge_manager_offline: Color::rgb(193, 104, 114),
        row_carried: Color::rgb(64, 58, 90),
        carried_stack_near: Color::rgb(58, 52, 84),
        carried_stack_far: Color::rgb(46, 42, 67),
        carried_stack_count_text: Color::rgb(30, 22, 48),
        row_button: Color::rgb(48, 51, 62),
        row_button_glyph: Color::rgb(222, 224, 232),
        archive_count: Color::rgb(155, 162, 179),
        archive_filter_edge_on: Color::rgb(142, 53, 64),
        archive_filter_edge: Color::rgb(91, 52, 59),
        archive_filter_fill_on: Color::rgb(59, 4, 16),
        archive_filter_fill: Color::rgb(38, 39, 49),
        archive_filter_mark_on: Color::rgb(255, 230, 233),
        archive_filter_label_on: Color::rgb(255, 237, 239),
        archive_filter_label: Color::rgb(205, 184, 189),
        rename_placeholder: Color::rgb(145, 150, 165),
        rename_text: Color::rgb(244, 245, 248),
        rename_hint: Color::rgb(155, 162, 179),
        chat_row_card_title: Color::rgb(244, 245, 248),
        chat_figures: Color::rgb(162, 169, 188),
        chat_high_priority: Color::rgb(235, 64, 72),
        chat_side_queue: Color::rgb(56, 168, 232),
        flake_gate_track: Color::rgb(62, 66, 82),
        chat_vm_access_icon: Color::rgb(111, 189, 238),
        divider: Color::rgb(48, 51, 62),
        divider_active: Color::rgb(108, 118, 148),
        group_1: Color::rgb(84, 124, 206),
        group_2: Color::rgb(198, 138, 70),
        group_3: Color::rgb(92, 174, 128),
        group_4: Color::rgb(166, 112, 196),
        group_5: Color::rgb(202, 100, 118),
        group_6: Color::rgb(74, 168, 180),
        chat_lineage: Color::rgb(203, 211, 230),
        chat_wait: Color::rgb(179, 157, 255),
        chat_wait_landed: Color::rgb(86, 78, 122),
        background: Color::rgb(24, 26, 33),
        new_chat_open: Color::rgb(96, 74, 168),
        new_chat: Color::rgb(73, 55, 132),
        new_chat_label: Color::rgb(242, 243, 247),
        new_app_open: Color::rgb(78, 96, 158),
        new_app: Color::rgb(52, 64, 110),
        new_app_label: Color::rgb(236, 239, 247),
        panel_button_open: Color::rgb(58, 67, 89),
        panel_button: Color::rgb(36, 40, 51),
        panel_button_label: Color::rgb(219, 225, 239),
        archive_empty: Color::rgb(145, 150, 165),
        drop_slot: Color::rgb(26, 28, 36),
        chat_tree_toggle: Color::rgb(186, 192, 208),
        usage_track: Color::rgb(41, 44, 55),
        usage_account_fact: Color::rgb(153, 158, 173),
        usage_reset_marker: Color::rgb(255, 255, 255),
        usage_ample: Color::rgb(56, 160, 111),
        usage_low: Color::rgb(179, 135, 33),
        usage_ample_text: Color::rgb(56, 160, 111),
        usage_low_text: Color::rgb(179, 135, 33),
        usage_spent: Color::rgb(202, 104, 112),
        usage_hover_heading: Color::rgb(133, 139, 156),
        usage_hover_label: Color::rgb(186, 190, 204),
        usage_divider: Color::rgb(44, 47, 59),
        usage_unmeasured: Color::rgb(141, 147, 164),
        usage_detail: Color::rgb(133, 139, 156),
        usage_failure: Color::rgb(186, 118, 124),
        usage_submeter_label: Color::rgb(186, 190, 204),
        usage_compact_line: Color::rgb(186, 190, 204),
        workspace_space_low: Color::rgb(255, 202, 72),
        workspace_space_critical: Color::rgb(255, 156, 155),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.row_selected = accent.recolor(self.row_selected, Role::Selection);
        self.active_change = accent.recolor(self.active_change, Role::Accent);
        self.row_carried = accent.recolor(self.row_carried, Role::Selection);
        self.divider_active = accent.recolor(self.divider_active, Role::Accent);
        self.new_chat_open = accent.recolor(self.new_chat_open, Role::ActiveControl);
        self.new_chat = accent.recolor(self.new_chat, Role::ActiveControl);
        self.new_app_open = accent.recolor(self.new_app_open, Role::ActiveControl);
        self.new_app = accent.recolor(self.new_app, Role::ActiveControl);
        self.panel_button_open = accent.recolor(self.panel_button_open, Role::Selection);
    }
}

/// The text sizes of the sidebar, in logical pixels at the designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarTypography {
    /// The label over the message field while a chat link is dragged onto it.
    pub chat_link_drop_label: f32,
    /// A chat row's title, the name typed while renaming it, and run-row
    /// titles.
    pub chat_title: f32,
    /// Everything on a chat row's second line.
    pub chat_row_line: f32,
    /// The exclamation mark on a pinned button awaiting a person's decision.
    pub manager_row_decision: f32,
    pub carried_stack_count: f32,
    /// The symbol on a chat row's archive or restore control.
    pub row_button: f32,
    pub archive_label: f32,
    pub archive_count: f32,
    /// The exclamation mark on the Archive row's workspace filter.
    pub archive_filter_mark: f32,
    /// The word on the Archive row's workspace filter.
    pub archive_filter_label: f32,
    /// The keys hint under a chat row's rename field.
    pub rename_hint: f32,
    /// The chat's title on the card a resting pointer raises beside a row.
    pub chat_row_card_title: f32,
    /// The space warning mark on the New Chat and New App buttons.
    pub workspace_space_sign: f32,
    /// A pinned status button's name on its first line.
    pub manager_row_label: f32,
    /// A pinned status button's status on its second line.
    pub manager_row_status: f32,
    pub new_chat: f32,
    pub new_app: f32,
    /// The Harness wishlist button's label in the sidebar, measured to fit.
    pub panel_button: f32,
    pub usage_hover_heading: f32,
    pub usage_hover_text: f32,
    /// The share left, at the end of a usage row's first line.
    pub usage_headline: f32,
    /// Supplemental account facts beside a usage row's provider name.
    pub usage_account_fact: f32,
    /// The provider name heading a usage row.
    pub usage_heading: f32,
    /// A usage row's detail line, or the reason it could not be read.
    pub usage_detail: f32,
    /// The billing cycle or reset a usage row with several meters names.
    pub usage_submeter_detail: f32,
    /// The provider name heading a usage row with several meters.
    pub usage_submeter_heading: f32,
    /// A submeter's share left, beside its name.
    pub usage_submeter_share: f32,
    pub usage_submeter_label: f32,
    /// The provider name on a squeezed usage row.
    pub usage_compact_heading: f32,
    /// The reading on a squeezed usage row.
    pub usage_compact_line: f32,
}

impl SidebarTypography {
    pub const ORIGINAL: Self = Self {
        chat_link_drop_label: 12.0,
        chat_title: 14.0,
        chat_row_line: 11.0,
        manager_row_decision: 18.0,
        carried_stack_count: 12.0,
        row_button: 14.0,
        archive_label: 14.0,
        archive_count: 12.0,
        archive_filter_mark: 14.0,
        archive_filter_label: 11.5,
        rename_hint: 11.0,
        chat_row_card_title: 13.0,
        workspace_space_sign: 22.0,
        manager_row_label: 14.0,
        manager_row_status: 11.0,
        new_chat: 16.0,
        new_app: 15.0,
        panel_button: 15.0,
        usage_hover_heading: 10.0,
        usage_hover_text: 11.5,
        usage_headline: 12.0,
        usage_account_fact: 9.5,
        usage_heading: 13.0,
        usage_detail: 10.5,
        usage_submeter_detail: 9.0,
        usage_submeter_heading: 12.0,
        usage_submeter_share: 9.0,
        usage_submeter_label: 9.0,
        usage_compact_heading: 10.0,
        usage_compact_line: 9.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the sidebar.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarShape {
    /// The corner of the status disc on sidebar pinned rows and chat cards.
    pub status_disc: i32,
    /// The rounding of the title bar attention sign's triangle corners.
    pub attention_sign: Fraction,
    /// The dot of the exclamation mark inside the title bar's attention sign.
    pub attention_mark_dot: Fraction,
    /// The corner of a chat row's archive or restore control.
    pub row_button: i32,
    /// The round sign replacing a chat row's status disc when it needs its
    /// reader.
    pub chat_attention_sign: Fraction,
    /// The corner of every sidebar row: chats, pinned rows and the drop
    /// slot.
    pub row: i32,
    pub rename_field: i32,
    /// The model's sign on the card a chat row raises.
    pub model_sign: i32,
    /// The disk-use sign on the card a chat row raises.
    pub disk_sign: i32,
    /// The corner of the wide buttons at the sidebar's top.
    pub button: i32,
    /// The corner of the Archive row's workspace filter.
    pub archive_filter: i32,
    pub group_bracket: i32,
}

impl SidebarShape {
    pub const ORIGINAL: Self = Self {
        status_disc: 4,
        attention_sign: Fraction(1.3),
        attention_mark_dot: Fraction(1.15),
        row_button: 6,
        chat_attention_sign: Fraction(7.5),
        row: 10,
        rename_field: 6,
        model_sign: 3,
        disk_sign: 3,
        button: 12,
        archive_filter: 8,
        group_bracket: 13,
    };
}

/// The layout distances of the sidebar, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SidebarSpacing {
    pub chat_link_drop_label_height: i32,
    /// Where that drop label's text rests below its top.
    pub chat_link_drop_label_baseline: i32,
    pub chat_menu_width: i32,
    /// The width of the card of lengths beside Stop counting for.
    pub excuse_lengths_width: i32,
    pub carried_stack_count_height: i32,
    /// Where the carried stack's count text rests below its top.
    pub carried_stack_count_baseline: i32,
    /// The column each line's sign stands in on a chat row's card.
    pub chat_row_card_sign_column: i32,
    /// The height of one title line on a chat row's card.
    pub chat_row_card_title_height: i32,
    /// The clear space between a chat row card's title and first fact.
    pub chat_row_card_title_gap: i32,
    pub chat_row_card_fact_gap: i32,
    /// The height of a chat row's glyph box, and a curved glyph's width.
    pub chat_glyph_size: i32,
    /// The width of the portcullis marking a running gate.
    pub chat_gate_running_icon_width: i32,
    pub chat_gate_running_icon_rail_height: i32,
    /// The width of the portcullis's bars and the focused-command prompt's
    /// stroke.
    pub chat_gate_running_icon_bar_width: i32,
    pub chat_gate_running_icon_bar_height: i32,
    pub chat_vm_access_icon_screen_width: i32,
    pub chat_vm_access_icon_screen_height: i32,
    pub divider_width: i32,
    /// How wide the divider is drawn while reached for or dragged.
    pub divider_active_width: i32,
    pub new_chat_height: i32,
    pub new_app_height: i32,
    /// The height of the pinned Flake hunt, Release Gate and Merge Manager
    /// rows.
    pub manager_row_height: i32,
    pub chat_row_height: i32,
    pub archive_row_height: i32,
    pub archive_workspace_filter_width: i32,
    /// How far a tree's fold triangle reaches above and below its row's middle.
    pub chat_tree_toggle_reach: i32,
    pub usage_row_height: i32,
    pub usage_bar_height: i32,
    pub usage_reset_marker_width: i32,
    pub usage_hover_heading_height: i32,
    pub usage_hover_line_height: i32,
    /// Where the usage hover card's heading rests in its band.
    pub usage_hover_heading_baseline: i32,
    /// Where one usage hover card line rests in its band.
    pub usage_hover_text_baseline: i32,
}

impl SidebarSpacing {
    pub const ORIGINAL: Self = Self {
        chat_link_drop_label_height: 24,
        chat_link_drop_label_baseline: 17,
        chat_menu_width: 246,
        excuse_lengths_width: 150,
        carried_stack_count_height: 20,
        carried_stack_count_baseline: 14,
        chat_row_card_sign_column: 18,
        chat_row_card_title_height: 18,
        chat_row_card_title_gap: 6,
        chat_row_card_fact_gap: 3,
        chat_glyph_size: 12,
        chat_gate_running_icon_width: 14,
        chat_gate_running_icon_rail_height: 2,
        chat_gate_running_icon_bar_width: 2,
        chat_gate_running_icon_bar_height: 5,
        chat_vm_access_icon_screen_width: 14,
        chat_vm_access_icon_screen_height: 8,
        divider_width: 1,
        divider_active_width: 3,
        new_chat_height: 50,
        new_app_height: 44,
        manager_row_height: 48,
        chat_row_height: 48,
        archive_row_height: 40,
        archive_workspace_filter_width: 70,
        chat_tree_toggle_reach: 4,
        usage_row_height: 40,
        usage_bar_height: 6,
        usage_reset_marker_width: 3,
        usage_hover_heading_height: 16,
        usage_hover_line_height: 16,
        usage_hover_heading_baseline: 11,
        usage_hover_text_baseline: 12,
    };
}

const GROUPS: &[&str] = &[
    "mutator.sidebar.group_1",
    "mutator.sidebar.group_2",
    "mutator.sidebar.group_3",
    "mutator.sidebar.group_4",
    "mutator.sidebar.group_5",
    "mutator.sidebar.group_6",
];

const ROW_STATES: &[&str] = &["mutator.sidebar.row_fill", "mutator.sidebar.row_selected"];

const ROW_AND_CARD: &[&str] = &[
    "mutator.sidebar.row_fill",
    "mutator.sidebar.row_selected",
    "mutator.sidebar.row_carried",
    "mutator.menu.fill",
];

const HEADER_GROUNDS: &[&str] = &["mutator.header.fill", "mutator.header.window_control_hover"];

const VEILS: &[&str] = &[
    "mutator.card.veil",
    "mutator.card.modal_veil",
    "mutator.dialogs.archive_veil",
];

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::selection(
        "mutator.sidebar.archive_filter_fill_on",
        "mutator.sidebar.row_selected",
    ),
    Pair::mark(
        "mutator.sidebar.archive_filter_mark_on",
        "mutator.sidebar.archive_filter_fill_on",
    ),
    Pair::text(
        "mutator.sidebar.archive_filter_label_on",
        "mutator.sidebar.archive_filter_fill_on",
    ),
    Pair::text(
        "mutator.sidebar.archive_filter_label",
        "mutator.sidebar.archive_filter_fill",
    ),
    Pair::text(
        "mutator.sidebar.carried_stack_count_text",
        "mutator.transcript.chat_badge_accent",
    ),
    Pair::text("mutator.sidebar.row_title", "mutator.sidebar.row_fill"),
    Pair::text("mutator.sidebar.row_title", "mutator.sidebar.row_carried"),
    Pair::mark(
        "mutator.sidebar.row_button_glyph",
        "mutator.sidebar.row_button",
    ),
    Pair::mark("mutator.sidebar.chat_high_priority", "mutator.menu.fill"),
    Pair::text("mutator.sidebar.rename_text", "mutator.field.fill"),
    Pair::text("mutator.sidebar.rename_text", "mutator.window.selection"),
    Pair::inactive("mutator.sidebar.rename_placeholder", "mutator.field.fill"),
    Pair::text(
        "mutator.sidebar.rename_hint",
        "mutator.sidebar.row_selected",
    ),
    Pair::mark(
        "mutator.sidebar.divider_active",
        "mutator.sidebar.background",
    ),
    Pair::mark(
        "mutator.sidebar.attention_sign_mark",
        "mutator.sidebar.attention_sign",
    )
    .shown(Shown::Cut),
    Pair::inactive(
        "mutator.sidebar.attention_sign_mark",
        "mutator.sidebar.attention_sign_quiet",
    ),
    // Elsewhere: the prepared-chat card's hint, and Test Jobs' queue arrow
    Pair::text("mutator.sidebar.pending_confirmation", "mutator.card.fill"),
    Pair::mark(
        "mutator.sidebar.chat_side_queue",
        "mutator.test_jobs.surface",
    ),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::selection(&["mutator.sidebar.row_selected"], GROUPS),
    PairGroup::selection(
        &[
            "mutator.sidebar.row_selected",
            "mutator.sidebar.row_carried",
            "mutator.sidebar.new_chat_open",
            "mutator.sidebar.new_app_open",
            "mutator.sidebar.panel_button_open",
        ],
        &["mutator.sidebar.background"],
    ),
    PairGroup::text(
        &["mutator.sidebar.new_chat_label"],
        &["mutator.sidebar.new_chat", "mutator.sidebar.new_chat_open"],
    ),
    PairGroup::text(
        &["mutator.sidebar.new_app_label"],
        &["mutator.sidebar.new_app", "mutator.sidebar.new_app_open"],
    ),
    PairGroup::text(
        &["mutator.sidebar.panel_button_label"],
        &[
            "mutator.sidebar.panel_button",
            "mutator.sidebar.panel_button_open",
        ],
    ),
    PairGroup::mark(
        &[
            "mutator.sidebar.workspace_space_low",
            "mutator.sidebar.workspace_space_critical",
        ],
        &[
            "mutator.sidebar.new_chat",
            "mutator.sidebar.new_chat_open",
            "mutator.sidebar.new_app",
            "mutator.sidebar.new_app_open",
        ],
    ),
    PairGroup::text(
        &["mutator.sidebar.row_title_selected"],
        &[
            "mutator.sidebar.row_selected",
            "mutator.sidebar.row_carried",
        ],
    ),
    PairGroup::text(
        &[
            "mutator.sidebar.manager_row_status",
            "mutator.sidebar.archive_count",
        ],
        ROW_STATES,
    ),
    PairGroup::mark(
        &[
            "mutator.sidebar.flake_hunt_running",
            "mutator.sidebar.merge_manager_online",
            "mutator.sidebar.merge_manager_offline",
            "mutator.sidebar.manager_row_decision",
            "mutator.sidebar.chat_tree_toggle",
        ],
        ROW_STATES,
    ),
    PairGroup::inactive(&["mutator.sidebar.flake_hunt_idle"], ROW_STATES),
    PairGroup::text(&["mutator.sidebar.chat_figures"], ROW_AND_CARD),
    PairGroup::mark(
        &[
            "mutator.sidebar.pending_confirmation",
            "mutator.sidebar.merged",
            "mutator.sidebar.queued",
            "mutator.sidebar.conflict",
            "mutator.sidebar.active_change",
            "mutator.sidebar.chat_coordinator",
            "mutator.sidebar.chat_auto_merge",
            "mutator.sidebar.chat_taken_over",
            "mutator.sidebar.chat_side_queue",
            "mutator.sidebar.chat_vm_access_icon",
        ],
        ROW_AND_CARD,
    ),
    PairGroup::mark(
        &["mutator.sidebar.archived_workspace_warning"],
        &[
            "mutator.sidebar.archive_filter_fill",
            "mutator.sidebar.row_fill",
            "mutator.sidebar.row_selected",
            "mutator.menu.fill",
        ],
    ),
    // An attention sign is a disc with an exclamation mark cut into it; a
    // merge badge is a disc with a glyph set in it.
    PairGroup::mark(
        &["mutator.sidebar.chat_sign_ink"],
        &[
            "mutator.sidebar.pending_confirmation",
            "mutator.sidebar.archived_workspace_warning",
            "mutator.status.attention",
        ],
    )
    .shown(Shown::Cut),
    PairGroup::mark(
        &["mutator.sidebar.chat_sign_ink"],
        &[
            "mutator.status.landed",
            "mutator.sidebar.merged",
            "mutator.sidebar.queued",
            "mutator.sidebar.conflict",
            "mutator.sidebar.active_change",
        ],
    )
    .shown(Shown::Glyph),
    PairGroup::mark(GROUPS, &["mutator.sidebar.background"]),
    PairGroup::mark(
        &["mutator.sidebar.chat_lineage", "mutator.sidebar.chat_wait"],
        &[
            "mutator.sidebar.background",
            "mutator.sidebar.row_fill",
            "mutator.sidebar.row_selected",
        ],
    ),
    PairGroup::inactive(
        &["mutator.sidebar.chat_wait_landed"],
        &[
            "mutator.sidebar.background",
            "mutator.sidebar.row_fill",
            "mutator.sidebar.row_selected",
        ],
    ),
    PairGroup::text(
        &[
            "mutator.sidebar.archive_empty",
            "mutator.sidebar.usage_account_fact",
            "mutator.sidebar.usage_ample_text",
            "mutator.sidebar.usage_low_text",
            "mutator.sidebar.usage_spent",
            "mutator.sidebar.usage_unmeasured",
            "mutator.sidebar.usage_detail",
            "mutator.sidebar.usage_failure",
            "mutator.sidebar.usage_submeter_label",
            "mutator.sidebar.usage_compact_line",
        ],
        &["mutator.sidebar.background"],
    ),
    PairGroup::mark(
        &[
            "mutator.sidebar.usage_ample",
            "mutator.sidebar.usage_low",
            "mutator.sidebar.usage_spent",
        ],
        &["mutator.sidebar.usage_track"],
    ),
    PairGroup::mark(
        &["mutator.sidebar.usage_reset_marker"],
        &[
            "mutator.sidebar.usage_track",
            "mutator.sidebar.usage_ample",
            "mutator.sidebar.usage_low",
        ],
    ),
    PairGroup::text(
        &[
            "mutator.sidebar.chat_row_card_title",
            "mutator.sidebar.usage_hover_heading",
            "mutator.sidebar.usage_hover_label",
            "mutator.sidebar.usage_reset_marker",
            "mutator.sidebar.usage_low_text",
        ],
        &["mutator.menu.fill"],
    ),
    PairGroup::mark(&["mutator.sidebar.attention_sign"], HEADER_GROUNDS),
    PairGroup::mark(&["mutator.sidebar.attention_sign"], VEILS).over("mutator.header.fill"),
    PairGroup::inactive(&["mutator.sidebar.attention_sign_quiet"], HEADER_GROUNDS),
    PairGroup::inactive(&["mutator.sidebar.attention_sign_quiet"], VEILS)
        .over("mutator.header.fill"),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[
    Status {
        warning: Some("mutator.sidebar.usage_low"),
        error: Some("mutator.sidebar.usage_spent"),
        success: Some("mutator.sidebar.usage_ample"),
        accent: "mutator.sidebar.active_change",
    },
    Status {
        warning: Some("mutator.sidebar.usage_low_text"),
        error: Some("mutator.sidebar.usage_spent"),
        success: Some("mutator.sidebar.usage_ample_text"),
        accent: "mutator.sidebar.active_change",
    },
    Status {
        warning: Some("mutator.sidebar.workspace_space_low"),
        error: Some("mutator.sidebar.workspace_space_critical"),
        success: None,
        accent: "mutator.sidebar.active_change",
    },
];

/// Sidebar group brackets carry no label so colour alone distinguishes adjacent groups, and the
/// prepared-chat line is distinguished from them by colour too.
pub(in crate::appearance::theme) const DISTINCT: &[Distinct] = &[Distinct {
    meaning: "the sidebar's chat groups",
    roles: &[
        "mutator.sidebar.group_1",
        "mutator.sidebar.group_2",
        "mutator.sidebar.group_3",
        "mutator.sidebar.group_4",
        "mutator.sidebar.group_5",
        "mutator.sidebar.group_6",
        "mutator.sidebar.chat_lineage",
    ],
}];
