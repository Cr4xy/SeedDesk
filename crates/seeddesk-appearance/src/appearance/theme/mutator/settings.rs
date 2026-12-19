//! The Mutator's Settings pages.

use super::super::super::Role;
use super::super::readability::{Pair, Status};
use super::super::{AccentRoles, Color};
use super::Fraction;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPalette {
    pub slider_groove: Color,
    pub slider_fill: Color,
    pub slider_knob: Color,
    /// The heading of a Settings page or section, and the total-cost figure
    /// beside it.
    pub heading: Color,
    /// The explanation under a heading on the General, Storage, Backup and
    /// Servers pages.
    pub caption: Color,
    pub slider_label: Color,
    /// The value a slider or stepper comes to, written beside it.
    pub readout: Color,
    /// The CPU target slider's filled part while the pool's default applies.
    pub slider_fill_default: Color,
    /// The CPU target's Default switch while the default applies.
    pub switch_on: Color,
    pub button_label: Color,
    pub tab_selected: Color,
    pub tab: Color,
    pub tab_label: Color,
    pub export_busy: Color,
    /// A line saying what went wrong on the General, Storage, Backup or Servers
    /// page.
    pub error: Color,
    /// The line saying where a backup stands, when nothing failed.
    pub backup_status: Color,
    pub checkbox_edge: Color,
    pub checkbox_on: Color,
    pub checkbox_off: Color,
    pub checkmark: Color,
    pub checkbox_label: Color,
    pub mounts_empty: Color,
    /// The face of a listed row: a directory, storage location or server.
    pub row: Color,
    pub path: Color,
    pub storage_problem: Color,
    pub storage_status: Color,
    /// Failures, refusals and questions needing care on the Providers and
    /// accounts pages.
    pub providers_error: Color,
    /// The explanation under the heading of the Providers page and a provider's
    /// accounts page.
    pub providers_caption: Color,
    /// A provider's button while a setup check runs or a path is edited.
    pub provider_button_disabled: Color,
    /// A provider's setup instructions and usage disclosure.
    pub provider_text: Color,
    /// The program path a provider uses, shown while nobody edits it.
    pub provider_path: Color,
    pub account_button_label: Color,
    pub sign_in_line: Color,
    pub account_detail: Color,
    pub server_ready: Color,
    /// A server's state line while it is checked, installed or not yet checked.
    pub server_working: Color,
    /// A server's state line while it waits for a command run as root.
    pub server_attention: Color,
    /// A server's state line when it is unreachable or out of step.
    pub server_problem: Color,
    pub server_disabled: Color,
    pub server_button_disabled: Color,
    pub server_button_disabled_label: Color,
    pub servers_note: Color,
    pub server_alias: Color,
    pub server_alias_disabled: Color,
    pub server_target_caption: Color,
    /// A server row's line of what the server has or how copying goes.
    pub server_detail: Color,
    pub command_box: Color,
    pub command: Color,
    pub server_problem_line: Color,
    /// A server row's line naming what the server lacks or why nothing shows.
    pub server_note_line: Color,
}

impl SettingsPalette {
    pub const ORIGINAL: Self = Self {
        slider_groove: Color::rgb(29, 32, 41),
        slider_fill: Color::rgb(74, 100, 188),
        slider_knob: Color::rgb(228, 231, 240),
        heading: Color::rgb(230, 232, 239),
        caption: Color::rgb(133, 139, 155),
        slider_label: Color::rgb(183, 188, 202),
        readout: Color::rgb(214, 218, 229),
        slider_fill_default: Color::rgb(67, 79, 116),
        switch_on: Color::rgb(74, 100, 188),
        button_label: Color::rgb(238, 240, 246),
        tab_selected: Color::rgb(74, 100, 188),
        tab: Color::rgb(38, 42, 54),
        tab_label: Color::rgb(238, 240, 246),
        export_busy: Color::rgb(52, 58, 74),
        error: Color::rgb(220, 110, 110),
        backup_status: Color::rgb(214, 218, 229),
        checkbox_edge: Color::rgb(93, 99, 118),
        checkbox_on: Color::rgb(96, 74, 168),
        checkbox_off: Color::rgb(20, 22, 28),
        checkmark: Color::rgb(242, 243, 247),
        checkbox_label: Color::rgb(230, 232, 239),
        mounts_empty: Color::rgb(145, 150, 165),
        row: Color::rgb(29, 32, 41),
        path: Color::rgb(214, 218, 229),
        storage_problem: Color::rgb(220, 110, 110),
        storage_status: Color::rgb(133, 139, 155),
        providers_error: Color::rgb(240, 143, 150),
        providers_caption: Color::rgb(150, 155, 170),
        provider_button_disabled: Color::rgb(42, 46, 58),
        provider_text: Color::rgb(169, 175, 191),
        provider_path: Color::rgb(169, 175, 191),
        account_button_label: Color::rgb(240, 242, 250),
        sign_in_line: Color::rgb(185, 190, 205),
        account_detail: Color::rgb(150, 155, 170),
        server_ready: Color::rgb(92, 196, 132),
        server_working: Color::rgb(183, 188, 202),
        server_attention: Color::rgb(232, 168, 82),
        server_problem: Color::rgb(220, 110, 110),
        server_disabled: Color::rgb(133, 139, 155),
        server_button_disabled: Color::rgb(38, 42, 54),
        server_button_disabled_label: Color::rgb(90, 96, 110),
        servers_note: Color::rgb(133, 139, 155),
        server_alias: Color::rgb(230, 232, 239),
        server_alias_disabled: Color::rgb(150, 155, 170),
        server_target_caption: Color::rgb(133, 139, 155),
        server_detail: Color::rgb(169, 175, 191),
        command_box: Color::rgb(20, 22, 28),
        command: Color::rgb(230, 232, 239),
        server_problem_line: Color::rgb(240, 143, 150),
        server_note_line: Color::rgb(133, 139, 155),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.slider_fill = accent.recolor(self.slider_fill, Role::ActiveControl);
        self.switch_on = accent.recolor(self.switch_on, Role::ActiveControl);
        self.tab_selected = accent.recolor(self.tab_selected, Role::ActiveControl);
    }
}

/// The text sizes of the Settings pages, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsTypography {
    /// The sign-in code field as a press maps it to a caret position.
    pub code_field: f32,
    /// Paths in rows and fields, and the names and readings beside sliders.
    pub path: f32,
    /// The heading of a Settings section, and the total-cost figure beside it.
    pub heading: f32,
    /// The explanation under a Settings heading, and the Servers page's notes.
    pub caption: f32,
    pub button: f32,
    pub tab: f32,
    pub backup_status: f32,
    pub checkmark: f32,
    pub checkbox_label: f32,
    pub mounts_empty: f32,
    pub add_button: f32,
    pub error: f32,
    /// The line under a listed storage location or account giving its state.
    pub row_detail: f32,
    /// The heading of the Providers page and of a provider's accounts page.
    pub providers_heading: f32,
    /// A provider's name and whether it is enabled.
    pub provider_name: f32,
    /// A provider's setup instructions and usage disclosure.
    pub provider_text: f32,
    /// The explanation of why only one Codex account can be connected.
    pub account_reason: f32,
    /// The name of a listed account, whether read or typed.
    pub account_name: f32,
    pub sign_in_line: f32,
    pub accounts_error: f32,
    pub server_alias: f32,
    pub server_target_caption: f32,
    pub server_state: f32,
    /// A server row's detail and problem lines.
    pub server_detail: f32,
}

impl SettingsTypography {
    pub const ORIGINAL: Self = Self {
        code_field: 13.0,
        path: 13.0,
        heading: 18.0,
        caption: 12.0,
        button: 12.0,
        tab: 12.0,
        backup_status: 12.0,
        checkmark: 11.0,
        checkbox_label: 13.0,
        mounts_empty: 14.0,
        add_button: 14.0,
        error: 12.0,
        row_detail: 11.0,
        providers_heading: 20.0,
        provider_name: 16.0,
        provider_text: 12.0,
        account_reason: 12.0,
        account_name: 14.0,
        sign_in_line: 12.0,
        accounts_error: 11.0,
        server_alias: 15.0,
        server_target_caption: 11.0,
        server_state: 13.0,
        server_detail: 11.5,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the Settings
/// pages.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsShape {
    pub slider_knob: Fraction,
    /// The corner of Settings tabs, row buttons, provider buttons and the
    /// Default switch.
    pub button: i32,
    /// The corner of the wider Add and Backup buttons.
    pub add_button: i32,
    /// The corner of a Settings checkbox; its face inside the edge rounds one
    /// less.
    pub checkbox: i32,
    /// The corner of a listed directory, storage location or server row.
    pub row: i32,
    pub field: i32,
    pub command_box: i32,
}

impl SettingsShape {
    pub const ORIGINAL: Self = Self {
        slider_knob: Fraction(8.0),
        button: 8,
        add_button: 9,
        checkbox: 4,
        row: 9,
        field: 9,
        command_box: 7,
    };
}

/// The layout distances of the Settings pages, in logical pixels at the
/// designed text size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSpacing {
    pub capacity_heading_baseline: i32,
    pub capacity_caption_baseline: i32,
    pub cpu_target_slider_top: i32,
    pub capacity_slider_height: i32,
    pub spend_top: i32,
    /// Baseline of the total-cost heading and its figure.
    pub spend_heading_baseline: i32,
    pub spend_caption_baseline: i32,
    /// Height of the total-cost readout's band, which the directory list stays
    /// below.
    pub spend_height: i32,
    pub mounts_heading_baseline: i32,
    pub mounts_caption_baseline: i32,
    /// Top of the read-only directory list.
    pub list_top: i32,
    /// Height of the groove drawn down the middle of a slider's band.
    pub slider_groove_height: i32,
    pub capacity_label_width: i32,
    pub capacity_readout_width: i32,
    /// Width of the control returning the CPU target to its default.
    pub capacity_automatic_width: i32,
    pub mount_row_height: i32,
    /// Width of a directory or storage row's Remove control.
    pub remove_width: i32,
    pub add_width: i32,
    /// Where the band a row's path is drawn in starts below the row's top.
    pub path_band_top: i32,
    /// Height of the band a row's path is drawn and selected in.
    pub path_band_height: i32,
    /// Height of a page tab while all tabs fit one row.
    pub tab_height: i32,
    /// Widest a page tab grows while all tabs stand equal in one row.
    pub tab_width: i32,
    /// Baseline of the heading on the Worktree storage and Backup pages.
    pub storage_heading_baseline: i32,
    /// Baseline of the first caption on the Worktree storage and Backup pages.
    pub storage_caption_baseline: i32,
    /// Baseline of the second caption on the Worktree storage and Backup pages.
    pub storage_second_caption_baseline: i32,
    /// Top of the storage location list and of the Backup page's buttons.
    pub storage_list_top: i32,
    pub storage_row_height: i32,
    pub backup_button_height: i32,
    /// Width the provider list's heading keeps beside the account buttons on
    /// its row.
    pub provider_heading_reserve: i32,
    pub account_name_least_width: i32,
    pub account_reason_least_width: i32,
    pub account_status_top: i32,
    pub server_control_height: i32,
    pub server_step_width: i32,
    /// Width of the CPU target value between a server row's step controls.
    pub server_value_width: i32,
    pub server_toggle_width: i32,
    pub server_remove_width: i32,
    pub server_copy_width: i32,
    pub server_target_caption_width: i32,
    /// How far the arrow keys and one wheel step move the Servers page.
    pub servers_scroll_step: i32,
    pub servers_note_height: i32,
    /// Band between the last server row and the field, holding a failed edit's
    /// line.
    pub servers_error_band: i32,
}

impl SettingsSpacing {
    pub const ORIGINAL: Self = Self {
        capacity_heading_baseline: 20,
        capacity_caption_baseline: 39,
        cpu_target_slider_top: 52,
        capacity_slider_height: 30,
        spend_top: 190,
        spend_heading_baseline: 206,
        spend_caption_baseline: 225,
        spend_height: 40,
        mounts_heading_baseline: 242,
        mounts_caption_baseline: 262,
        list_top: 286,
        slider_groove_height: 6,
        capacity_label_width: 48,
        capacity_readout_width: 66,
        capacity_automatic_width: 96,
        mount_row_height: 40,
        remove_width: 78,
        add_width: 78,
        path_band_top: 9,
        path_band_height: 20,
        tab_height: 34,
        tab_width: 132,
        storage_heading_baseline: 20,
        storage_caption_baseline: 43,
        storage_second_caption_baseline: 62,
        storage_list_top: 84,
        storage_row_height: 58,
        backup_button_height: 40,
        provider_heading_reserve: 140,
        account_name_least_width: 40,
        account_reason_least_width: 240,
        account_status_top: 121,
        server_control_height: 30,
        server_step_width: 30,
        server_value_width: 60,
        server_toggle_width: 84,
        server_remove_width: 80,
        server_copy_width: 72,
        server_target_caption_width: 78,
        servers_scroll_step: 40,
        servers_note_height: 32,
        servers_error_band: 34,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.settings.heading", "mutator.window.background"),
    Pair::text("mutator.settings.caption", "mutator.window.background"),
    Pair::text("mutator.settings.slider_label", "mutator.window.background"),
    Pair::text("mutator.settings.readout", "mutator.window.background"),
    Pair::text("mutator.settings.error", "mutator.window.background"),
    Pair::text(
        "mutator.settings.backup_status",
        "mutator.window.background",
    ),
    Pair::text(
        "mutator.settings.checkbox_label",
        "mutator.window.background",
    ),
    Pair::text("mutator.settings.mounts_empty", "mutator.window.background"),
    Pair::text(
        "mutator.settings.providers_error",
        "mutator.window.background",
    ),
    Pair::text(
        "mutator.settings.providers_caption",
        "mutator.window.background",
    ),
    Pair::text(
        "mutator.settings.provider_text",
        "mutator.window.background",
    ),
    Pair::text("mutator.settings.sign_in_line", "mutator.window.background"),
    Pair::text(
        "mutator.settings.account_detail",
        "mutator.window.background",
    ),
    Pair::text("mutator.settings.servers_note", "mutator.window.background"),
    Pair::selection("mutator.settings.tab_selected", "mutator.window.background"),
    Pair::selection("mutator.settings.switch_on", "mutator.window.background"),
    Pair::selection("mutator.settings.checkbox_on", "mutator.window.background"),
    Pair::mark("mutator.settings.checkmark", "mutator.settings.checkbox_on"),
    // An unticked checkbox, whose face is the background's own colour: its
    // outline is the only sign of it.
    Pair::mark(
        "mutator.settings.checkbox_edge",
        "mutator.window.background",
    ),
    // A slider: its knob, which says where it stands, and the filled part
    // behind it. The fill repeats what the knob says, so it is held to
    // nothing beyond staying apart from the default fill.
    Pair::mark("mutator.settings.slider_knob", "mutator.window.background"),
    Pair::mark(
        "mutator.settings.slider_knob",
        "mutator.settings.slider_groove",
    ),
    Pair::mark(
        "mutator.settings.slider_knob",
        "mutator.settings.slider_fill",
    ),
    Pair::mark(
        "mutator.settings.slider_knob",
        "mutator.settings.slider_fill_default",
    ),
    Pair::inactive(
        "mutator.settings.slider_fill_default",
        "mutator.settings.slider_groove",
    ),
    Pair::text(
        "mutator.settings.tab_label",
        "mutator.settings.tab_selected",
    ),
    Pair::text("mutator.settings.tab_label", "mutator.settings.tab"),
    Pair::text(
        "mutator.settings.button_label",
        "mutator.settings.switch_on",
    ),
    Pair::text("mutator.settings.button_label", "mutator.button.plain"),
    Pair::text("mutator.settings.button_label", "mutator.button.action"),
    Pair::text(
        "mutator.settings.button_label",
        "mutator.settings.export_busy",
    ),
    Pair::text(
        "mutator.settings.button_label",
        "mutator.settings.provider_button_disabled",
    ),
    Pair::text(
        "mutator.settings.account_button_label",
        "mutator.button.action",
    ),
    Pair::inactive(
        "mutator.settings.server_button_disabled_label",
        "mutator.settings.server_button_disabled",
    ),
    Pair::text("mutator.settings.path", "mutator.settings.row"),
    Pair::text("mutator.settings.storage_problem", "mutator.settings.row"),
    Pair::text("mutator.settings.storage_status", "mutator.settings.row"),
    Pair::text("mutator.settings.readout", "mutator.settings.row"),
    Pair::text("mutator.settings.server_ready", "mutator.settings.row"),
    Pair::text("mutator.settings.server_working", "mutator.settings.row"),
    Pair::text("mutator.settings.server_attention", "mutator.settings.row"),
    Pair::text("mutator.settings.server_problem", "mutator.settings.row"),
    Pair::text("mutator.settings.server_disabled", "mutator.settings.row"),
    Pair::text("mutator.settings.server_alias", "mutator.settings.row"),
    Pair::text(
        "mutator.settings.server_alias_disabled",
        "mutator.settings.row",
    ),
    Pair::text(
        "mutator.settings.server_target_caption",
        "mutator.settings.row",
    ),
    Pair::text("mutator.settings.server_detail", "mutator.settings.row"),
    Pair::text(
        "mutator.settings.server_problem_line",
        "mutator.settings.row",
    ),
    Pair::text("mutator.settings.server_note_line", "mutator.settings.row"),
    Pair::text("mutator.settings.command", "mutator.settings.command_box"),
    Pair::text("mutator.settings.provider_path", "mutator.field.fill"),
    Pair::text("mutator.settings.path", "mutator.window.selection"),
    Pair::text("mutator.settings.command", "mutator.window.selection"),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[Status {
    warning: Some("mutator.settings.server_attention"),
    error: Some("mutator.settings.server_problem"),
    success: Some("mutator.settings.server_ready"),
    accent: "mutator.settings.tab_selected",
}];
