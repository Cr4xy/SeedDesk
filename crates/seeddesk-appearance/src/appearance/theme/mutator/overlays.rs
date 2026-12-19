//! What stands over the window for a moment: consent cards, the Flake Gate
//! panel, the picture viewer, the VM screen, window control and chat settings.

use super::super::super::Role;
use super::super::readability::{Pair, PairGroup, Status};
use super::super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayPalette {
    /// The heading over a row of models in the Coordinator section.
    pub coordinator_heading: Color,
    /// The Coordinator switch's track while the mode is off.
    pub coordinator_switch_off: Color,
    /// The Coordinator switch's track while off, under the pointer.
    pub coordinator_switch_off_hover: Color,
    pub coordinator_switch_knob: Color,
    pub consent_detail: Color,
    /// The line on a consent card naming the digest or opening below it.
    pub consent_label: Color,
    /// The frozen request's digest written out on a consent card.
    pub consent_digest: Color,
    /// The notes on a consent card about waiting, completeness and keys.
    pub consent_hint: Color,
    /// The Start soak button on the flake soak card.
    pub soak_start: Color,
    /// A consent card's approving button before the card has been displayed.
    pub consent_preparing: Color,
    pub consent_deny: Color,
    pub consent_button_label: Color,
    pub diagnostic_edge: Color,
    pub diagnostic_heading: Color,
    /// The Review locally button on the raw diagnostics card.
    pub diagnostic_review: Color,
    /// The Share once button on the raw diagnostics card.
    pub diagnostic_share: Color,
    pub prepare_chat_edge: Color,
    pub prepare_chat_heading: Color,
    /// The line under the Prepare-chat card's heading saying who asked.
    pub prepare_chat_subtitle: Color,
    pub prepare_chat_opening: Color,
    /// The Prepare chat button on the Prepare-chat card.
    pub prepare_chat_confirm: Color,
    /// The Flake Gate heading and each test's name in the panel and sign-off
    /// card.
    pub flake_gate_name: Color,
    /// Details, outstanding standings and the close mark in the Flake Gate
    /// panel.
    pub flake_gate_detail: Color,
    /// A section heading among the Flake Gate rows.
    pub flake_gate_section: Color,
    /// The Flake Gate row under the pointer or keyboard highlight.
    pub flake_gate_row_hover: Color,
    pub flake_sign_off_explanation: Color,
    /// The box behind a picture in the viewer, around a picture that does not
    /// fill it.
    pub picture_viewer_backing: Color,
    pub picture_viewer_heading: Color,
    /// The line under the picture viewer's heading saying how to close it.
    pub picture_viewer_subtitle: Color,
    pub chat_settings_chip: Color,
    pub chat_settings_chip_hover: Color,
    pub chat_settings_chip_label: Color,
    /// A chosen Settings card choice, and the Coordinator switch while on.
    pub chat_settings_chip_chosen: Color,
    /// A chosen Settings card choice, or the switch while on, under the
    /// pointer.
    pub chat_settings_chip_chosen_hover: Color,
    pub chat_settings_chip_chosen_label: Color,
    /// The title of each section of the chat Settings card.
    pub chat_settings_title: Color,
    pub chat_settings_detail: Color,
    pub chat_settings_chosen_detail: Color,
    pub chat_settings_divider: Color,
    /// A chat setting pressed but not yet applied, here and in the header
    /// control.
    pub chat_settings_pending: Color,
    /// The notice standing over the bottom of the guest's screen.
    pub vm_screen_notice: Color,
    /// What the guest's screen is drawn on, and what surrounds a picture.
    pub vm_screen_backing: Color,
    /// The title band across the top of the VM screen window.
    pub vm_screen_band: Color,
    pub vm_screen_band_edge: Color,
    /// The VM screen window's heading, the chat's name.
    pub vm_screen_heading: Color,
    /// The notice's text while it reports a failure.
    pub vm_screen_failure: Color,
    /// The notice's text while it reports no failure.
    pub vm_screen_notice_text: Color,
    pub window_control_panel: Color,
    pub window_control_heading: Color,
    /// The windows and explanations listed on the window control panel.
    pub window_control_text: Color,
    /// A window control panel button once the panel has been displayed.
    pub window_control_button: Color,
    /// A window control panel button before the panel has been displayed.
    pub window_control_preparing: Color,
    pub window_control_button_label: Color,
}

impl OverlayPalette {
    pub const ORIGINAL: Self = Self {
        coordinator_heading: Color::rgb(132, 137, 152),
        coordinator_switch_off: Color::rgb(58, 63, 78),
        coordinator_switch_off_hover: Color::rgb(70, 77, 96),
        coordinator_switch_knob: Color::rgb(238, 240, 246),
        consent_detail: Color::rgb(216, 218, 226),
        consent_label: Color::rgb(151, 158, 178),
        consent_digest: Color::rgb(230, 232, 239),
        consent_hint: Color::rgb(151, 158, 178),
        soak_start: Color::rgb(169, 97, 37),
        consent_preparing: Color::rgb(76, 77, 82),
        consent_deny: Color::rgb(137, 61, 70),
        consent_button_label: Color::rgb(248, 249, 251),
        diagnostic_edge: Color::rgb(83, 72, 46),
        diagnostic_heading: Color::rgb(249, 226, 166),
        diagnostic_review: Color::rgb(69, 76, 96),
        diagnostic_share: Color::rgb(153, 105, 10),
        prepare_chat_edge: Color::rgb(76, 68, 118),
        prepare_chat_heading: Color::rgb(214, 205, 249),
        prepare_chat_subtitle: Color::rgb(196, 190, 216),
        prepare_chat_opening: Color::rgb(230, 232, 239),
        prepare_chat_confirm: Color::rgb(96, 74, 168),
        flake_gate_name: Color::rgb(236, 238, 245),
        flake_gate_detail: Color::rgb(169, 175, 190),
        flake_gate_section: Color::rgb(163, 169, 186),
        flake_gate_row_hover: Color::rgb(56, 63, 79),
        flake_sign_off_explanation: Color::rgb(202, 188, 154),
        picture_viewer_backing: Color::rgb(16, 17, 22),
        picture_viewer_heading: Color::rgb(236, 240, 250),
        picture_viewer_subtitle: Color::rgb(150, 157, 174),
        chat_settings_chip: Color::rgb(43, 47, 59),
        chat_settings_chip_hover: Color::rgb(58, 64, 82),
        chat_settings_chip_label: Color::rgb(222, 226, 236),
        chat_settings_chip_chosen: Color::rgb(64, 98, 164),
        chat_settings_chip_chosen_hover: Color::rgb(64, 98, 163),
        chat_settings_chip_chosen_label: Color::rgb(255, 255, 255),
        chat_settings_title: Color::rgb(238, 240, 246),
        chat_settings_detail: Color::rgb(166, 172, 189),
        chat_settings_chosen_detail: Color::rgb(214, 224, 246),
        chat_settings_divider: Color::rgb(52, 56, 70),
        chat_settings_pending: Color::rgb(255, 196, 92),
        vm_screen_notice: Color::rgb(36, 39, 49),
        vm_screen_backing: Color::rgb(16, 17, 22),
        vm_screen_band: Color::rgb(26, 29, 37),
        vm_screen_band_edge: Color::rgb(48, 51, 62),
        vm_screen_heading: Color::rgb(236, 240, 250),
        vm_screen_failure: Color::rgb(250, 190, 195),
        vm_screen_notice_text: Color::rgb(170, 177, 194),
        window_control_panel: Color::rgb(31, 36, 46),
        window_control_heading: Color::rgb(243, 246, 252),
        window_control_text: Color::rgb(207, 215, 229),
        window_control_button: Color::rgb(55, 106, 104),
        window_control_preparing: Color::rgb(67, 70, 79),
        window_control_button_label: Color::rgb(246, 249, 251),
    };

    /// Gives every accent-type role here the colour `accent` sets for it,
    /// each at its own opacity.
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.chat_settings_chip_chosen =
            accent.recolor(self.chat_settings_chip_chosen, Role::ActiveControl);
        self.chat_settings_chip_chosen_hover =
            accent.recolor(self.chat_settings_chip_chosen_hover, Role::ActiveControl);
    }
}

/// The text sizes of the overlays, in logical pixels at the designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayTypography {
    pub coordinator_heading: f32,
    pub coordinator_toggle_name: f32,
    /// The line under the name on a Coordinator model toggle.
    pub coordinator_toggle_model: f32,
    /// The Prepare-chat card's summary of models, counts and opening size.
    pub prepare_chat_targets: f32,
    pub prepare_chat_opening: f32,
    /// The lines under a trusted card's heading saying what approves it.
    pub consent_subtitle: f32,
    pub consent_detail: f32,
    pub consent_label: f32,
    pub consent_digest: f32,
    pub consent_hint: f32,
    pub consent_button_label: f32,
    /// A test's name in the Flake Gate panel and on the sign-off card.
    pub flake_gate_name: f32,
    /// Details, standings, sections and controls in the Flake Gate panel.
    pub flake_gate_detail: f32,
    pub flake_gate_title: f32,
    pub flake_gate_close: f32,
    pub flake_sign_off_button_label: f32,
    pub picture_viewer_heading: f32,
    pub picture_viewer_subtitle: f32,
    pub chat_settings_title: f32,
    pub chat_settings_detail: f32,
    /// The number on a subagent limit choice.
    pub subagent_chip: f32,
    pub vm_screen_heading: f32,
    pub vm_screen_notice: f32,
    pub window_control_heading: f32,
    pub window_control_text: f32,
    pub window_control_button_label: f32,
}

impl OverlayTypography {
    pub const ORIGINAL: Self = Self {
        coordinator_heading: 11.0,
        coordinator_toggle_name: 12.0,
        coordinator_toggle_model: 10.5,
        prepare_chat_targets: 11.5,
        prepare_chat_opening: 12.5,
        consent_subtitle: 12.0,
        consent_detail: 12.0,
        consent_label: 11.0,
        consent_digest: 11.0,
        consent_hint: 11.0,
        consent_button_label: 12.0,
        flake_gate_name: 14.0,
        flake_gate_detail: 12.0,
        flake_gate_title: 19.0,
        flake_gate_close: 16.0,
        flake_sign_off_button_label: 14.0,
        picture_viewer_heading: 17.0,
        picture_viewer_subtitle: 12.5,
        chat_settings_title: 15.0,
        chat_settings_detail: 12.5,
        subagent_chip: 14.0,
        vm_screen_heading: 17.0,
        vm_screen_notice: 12.5,
        window_control_heading: 19.0,
        window_control_text: 14.0,
        window_control_button_label: 13.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the overlays.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlayShape {
    /// The corner every consent card's buttons share.
    pub consent_button: i32,
    /// The corner of a Flake Gate row's hover lift.
    pub flake_gate_row: i32,
    pub flake_gate_sign_off: i32,
    pub flake_sign_off_button: i32,
    pub vm_screen_notice: i32,
    pub window_control_panel: i32,
    pub window_control_button: i32,
}

impl OverlayShape {
    pub const ORIGINAL: Self = Self {
        consent_button: 10,
        flake_gate_row: 8,
        flake_gate_sign_off: 7,
        flake_sign_off_button: 9,
        vm_screen_notice: 8,
        window_control_panel: 14,
        window_control_button: 8,
    };
}

/// The layout distances of the overlays, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverlaySpacing {
    /// Where the first changed file's row sits below the Changes card's top
    /// edge.
    pub changed_files_list_top: i32,
    pub changed_files_row_height: i32,
    /// A changed file's row that also names who wrote the file.
    pub changed_files_attributed_row_height: i32,
    /// The content width of the Settings card's Subagents section.
    pub subagent_section_width: i32,
    /// The Coordinator section's content width when both sections stand side by
    /// side.
    pub coordinator_section_width: i32,
    pub chat_settings_column_gap: i32,
    pub coordinator_heading_height: i32,
    pub coordinator_toggle_height: i32,
    /// The size of the backend dot on a Coordinator model toggle.
    pub coordinator_toggle_dot: i32,
    /// The height of a consent card's buttons.
    pub diagnostic_consent_button_height: i32,
    pub prepared_chat_consent_targets_top: i32,
    pub prepared_chat_consent_targets_height: i32,
    pub prepared_chat_consent_target_line_height: i32,
    pub prepared_chat_consent_opening_top: i32,
    pub prepared_chat_consent_opening_line_height: i32,
    /// Where the Flake Gate panel's first row sits, clear of its heading.
    pub flake_gate_list_top: i32,
    /// The height of a Flake Gate row: the test, and what is known about it.
    pub flake_gate_row_height: i32,
    pub flake_gate_section_height: i32,
    /// The width of a Flake Gate row's Sign off control.
    pub flake_gate_sign_off_width: i32,
    /// The height of a Flake Gate row's Sign off control.
    pub flake_gate_sign_off_height: i32,
    pub flake_gate_footer_height: i32,
    /// Where the picture begins below the picture viewer card's top edge.
    pub picture_viewer_picture_top: i32,
    pub picture_viewer_heading_baseline: i32,
    pub picture_viewer_subtitle_baseline: i32,
    /// Where a Settings card section's title rests below the section's top.
    pub chat_settings_title_baseline: i32,
    pub chat_settings_detail_line: i32,
    pub subagent_chip_height: i32,
    pub vm_screen_header_height: i32,
    /// Where the guest's screen begins below the VM screen window's top edge.
    pub vm_screen_picture_top: i32,
    pub vm_screen_notice_height: i32,
    /// Where the notice's text rests inside it.
    pub vm_screen_notice_baseline: i32,
    pub vm_screen_heading_baseline: i32,
}

impl OverlaySpacing {
    pub const ORIGINAL: Self = Self {
        changed_files_list_top: 96,
        changed_files_row_height: 30,
        changed_files_attributed_row_height: 52,
        subagent_section_width: 268,
        coordinator_section_width: 330,
        chat_settings_column_gap: 28,
        coordinator_heading_height: 18,
        coordinator_toggle_height: 38,
        coordinator_toggle_dot: 6,
        diagnostic_consent_button_height: 38,
        prepared_chat_consent_targets_top: 74,
        prepared_chat_consent_targets_height: 120,
        prepared_chat_consent_target_line_height: 15,
        prepared_chat_consent_opening_top: 226,
        prepared_chat_consent_opening_line_height: 17,
        flake_gate_list_top: 92,
        flake_gate_row_height: 46,
        flake_gate_section_height: 28,
        flake_gate_sign_off_width: 84,
        flake_gate_sign_off_height: 22,
        flake_gate_footer_height: 34,
        picture_viewer_picture_top: 82,
        picture_viewer_heading_baseline: 42,
        picture_viewer_subtitle_baseline: 66,
        chat_settings_title_baseline: 30,
        chat_settings_detail_line: 17,
        subagent_chip_height: 32,
        vm_screen_header_height: 54,
        vm_screen_picture_top: 68,
        vm_screen_notice_height: 28,
        vm_screen_notice_baseline: 19,
        vm_screen_heading_baseline: 34,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    // Flake Gate row hover and the sign-off card's Cancel control, whose face
    // is the card's edge colour.
    Pair::selection("mutator.overlays.flake_gate_row_hover", "mutator.card.fill"),
    Pair::text("mutator.overlays.flake_gate_detail", "mutator.card.edge"),
    // A consent card button while its action is being prepared.
    Pair::inactive(
        "mutator.overlays.consent_button_label",
        "mutator.overlays.consent_preparing",
    ),
    Pair::text(
        "mutator.overlays.vm_screen_heading",
        "mutator.overlays.vm_screen_band",
    ),
    Pair::text(
        "mutator.overlays.vm_screen_failure",
        "mutator.overlays.vm_screen_notice",
    ),
    Pair::text(
        "mutator.overlays.vm_screen_notice_text",
        "mutator.overlays.vm_screen_notice",
    ),
    Pair::text(
        "mutator.overlays.window_control_heading",
        "mutator.overlays.window_control_panel",
    ),
    Pair::text(
        "mutator.overlays.window_control_text",
        "mutator.overlays.window_control_panel",
    ),
    Pair::text(
        "mutator.overlays.window_control_button_label",
        "mutator.overlays.window_control_button",
    ),
    Pair::inactive(
        "mutator.overlays.window_control_button_label",
        "mutator.overlays.window_control_preparing",
    ),
];

pub(in crate::appearance::theme) const PAIR_GROUPS: &[PairGroup] = &[
    // The chat's Settings card, drawn on the menu's face.
    PairGroup::text(
        &[
            "mutator.overlays.chat_settings_title",
            "mutator.overlays.chat_settings_detail",
            "mutator.overlays.chat_settings_pending",
            "mutator.overlays.coordinator_heading",
        ],
        &["mutator.menu.fill"],
    ),
    // The header's Settings button while a new limit is being applied.
    PairGroup::text(
        &["mutator.overlays.chat_settings_pending"],
        &[
            "mutator.header.settings_fill",
            "mutator.header.settings_open_fill",
        ],
    ),
    PairGroup::selection(
        &[
            "mutator.overlays.chat_settings_chip_chosen",
            "mutator.overlays.chat_settings_chip_chosen_hover",
        ],
        &["mutator.menu.fill"],
    ),
    // A chip or model toggle that is not chosen, plain and under the pointer.
    PairGroup::text(
        &[
            "mutator.overlays.chat_settings_chip_label",
            "mutator.overlays.chat_settings_detail",
        ],
        &[
            "mutator.overlays.chat_settings_chip",
            "mutator.overlays.chat_settings_chip_hover",
        ],
    ),
    // A chosen chip or model toggle, plain and under the pointer.
    PairGroup::text(
        &[
            "mutator.overlays.chat_settings_chip_chosen_label",
            "mutator.overlays.chat_settings_chosen_detail",
        ],
        &[
            "mutator.overlays.chat_settings_chip_chosen",
            "mutator.overlays.chat_settings_chip_chosen_hover",
        ],
    ),
    // The Coordinator switch's knob, whose place is the only sign of its state.
    PairGroup::mark(
        &["mutator.overlays.coordinator_switch_knob"],
        &[
            "mutator.overlays.coordinator_switch_off",
            "mutator.overlays.coordinator_switch_off_hover",
            "mutator.overlays.chat_settings_chip_chosen",
            "mutator.overlays.chat_settings_chip_chosen_hover",
        ],
    ),
    // The consent cards, the Flake Gate panel, its sign-off card and the
    // picture viewer, drawn on a card's face.
    PairGroup::text(
        &[
            "mutator.overlays.consent_detail",
            "mutator.overlays.consent_label",
            "mutator.overlays.consent_digest",
            "mutator.overlays.consent_hint",
            "mutator.overlays.diagnostic_heading",
            "mutator.overlays.prepare_chat_heading",
            "mutator.overlays.prepare_chat_subtitle",
            "mutator.overlays.prepare_chat_opening",
            "mutator.overlays.flake_gate_section",
            "mutator.overlays.flake_sign_off_explanation",
            "mutator.overlays.picture_viewer_heading",
            "mutator.overlays.picture_viewer_subtitle",
        ],
        &["mutator.card.fill"],
    ),
    PairGroup::text(
        &[
            "mutator.overlays.flake_gate_name",
            "mutator.overlays.flake_gate_detail",
        ],
        &["mutator.card.fill", "mutator.overlays.flake_gate_row_hover"],
    ),
    PairGroup::text(
        &["mutator.overlays.consent_button_label"],
        &[
            "mutator.overlays.soak_start",
            "mutator.overlays.diagnostic_review",
            "mutator.overlays.diagnostic_share",
            "mutator.overlays.consent_deny",
            "mutator.overlays.prepare_chat_confirm",
        ],
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
