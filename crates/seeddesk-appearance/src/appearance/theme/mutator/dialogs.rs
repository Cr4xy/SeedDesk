//! The dialogs that stand over the conversation: the model picker, the New App
//! form, templates and the archive confirmation.

use super::super::readability::{Pair, Status};
use super::super::Color;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogPalette {
    pub archive_edge: Color,
    pub archive_heading: Color,
    pub archive_title: Color,
    pub archive_reason: Color,
    pub archive_hint: Color,
    pub archive_confirm: Color,
    pub archive_keep: Color,
    pub archive_button_label: Color,
    pub archive_veil: Color,
    /// The label above each New App field and the location box.
    pub new_app_label: Color,
    pub new_app_create: Color,
    pub new_app_create_label: Color,
    pub new_app_error: Color,
    pub field_focus_edge: Color,
    pub field_edge: Color,
    pub new_app_chevron: Color,
    pub new_app_location_kind: Color,
    pub new_app_checkbox_focus: Color,
    pub new_app_checkbox_edge: Color,
    pub new_app_checkbox_checked: Color,
    pub new_app_checkbox: Color,
    pub new_app_tick: Color,
    pub new_app_interactive_focus: Color,
    pub new_app_interactive: Color,
    pub new_app_interactive_note: Color,
    /// The caret in the New App fields and the template message.
    pub field_caret: Color,
    /// What the description field says while preparing or unable to show its
    /// text.
    pub new_app_field_notice: Color,
    /// The heading of the model picker and the template dialogs.
    pub title: Color,
    pub subtitle: Color,
    pub picker_row_heading: Color,
    pub picker_tile_highlight: Color,
    pub picker_tile: Color,
    pub picker_headline: Color,
    pub picker_subhead: Color,
    pub picker_description: Color,
    pub picker_hint: Color,
    pub template_row_selected: Color,
    pub template_row: Color,
    pub template_row_name: Color,
    pub template_delete: Color,
    pub template_delete_label: Color,
    /// The Cancel and Retry controls, and the Save as template Cancel.
    pub template_button: Color,
    pub template_chooser_button_label: Color,
    /// The Retry label while no message is left unsaved.
    pub template_retry_disabled: Color,
    pub template_hint: Color,
    pub template_name_placeholder: Color,
    pub template_name: Color,
    pub template_save: Color,
    pub template_naming_button_label: Color,
}

impl DialogPalette {
    pub const ORIGINAL: Self = Self {
        archive_edge: Color::rgb(83, 66, 46),
        archive_heading: Color::rgb(249, 226, 166),
        archive_title: Color::rgb(202, 188, 154),
        archive_reason: Color::rgb(226, 228, 236),
        archive_hint: Color::rgb(151, 158, 178),
        archive_confirm: Color::rgb(137, 61, 70),
        archive_keep: Color::rgb(58, 62, 76),
        archive_button_label: Color::rgb(248, 249, 251),
        archive_veil: Color::rgba(8, 9, 12, 216),
        new_app_label: Color::rgb(132, 137, 152),
        new_app_create: Color::rgb(64, 82, 148),
        new_app_create_label: Color::rgb(242, 243, 247),
        new_app_error: Color::rgb(242, 111, 123),
        field_focus_edge: Color::rgb(113, 93, 188),
        field_edge: Color::rgb(103, 108, 124),
        new_app_chevron: Color::rgb(170, 175, 190),
        new_app_location_kind: Color::rgb(165, 170, 185),
        new_app_checkbox_focus: Color::rgb(150, 132, 224),
        new_app_checkbox_edge: Color::rgb(102, 108, 127),
        new_app_checkbox_checked: Color::rgb(96, 74, 168),
        new_app_checkbox: Color::rgb(20, 22, 28),
        new_app_tick: Color::rgb(242, 243, 247),
        new_app_interactive_focus: Color::rgb(242, 243, 247),
        new_app_interactive: Color::rgb(206, 211, 224),
        new_app_interactive_note: Color::rgb(132, 137, 152),
        field_caret: Color::rgb(226, 228, 236),
        new_app_field_notice: Color::rgb(180, 186, 204),
        title: Color::rgb(242, 243, 247),
        subtitle: Color::rgb(150, 155, 170),
        picker_row_heading: Color::rgb(132, 137, 152),
        picker_tile_highlight: Color::rgb(64, 61, 79),
        picker_tile: Color::rgb(40, 43, 54),
        picker_headline: Color::rgb(244, 245, 249),
        picker_subhead: Color::rgb(214, 218, 230),
        picker_description: Color::rgb(165, 170, 185),
        picker_hint: Color::rgb(138, 143, 158),
        template_row_selected: Color::rgb(75, 66, 114),
        template_row: Color::rgb(40, 43, 54),
        template_row_name: Color::rgb(239, 241, 247),
        template_delete: Color::rgb(83, 45, 52),
        template_delete_label: Color::rgb(242, 199, 203),
        template_button: Color::rgb(50, 54, 67),
        template_chooser_button_label: Color::rgb(229, 232, 241),
        template_retry_disabled: Color::rgb(100, 104, 116),
        template_hint: Color::rgb(137, 142, 158),
        template_name_placeholder: Color::rgb(132, 137, 152),
        template_name: Color::rgb(236, 238, 245),
        template_save: Color::rgb(83, 68, 171),
        template_naming_button_label: Color::rgb(240, 241, 247),
    };
}

/// The text sizes of the dialogs, in logical pixels at the designed text size.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogTypography {
    pub archive_heading: f32,
    /// The chat's title, the reasons and the answers on the archive question.
    pub archive_text: f32,
    pub archive_hint: f32,
    /// The text in the New App fields and the interactive-session label.
    pub new_app_field: f32,
    /// The label above each New App field and the location box.
    pub new_app_label: f32,
    pub new_app_create_label: f32,
    pub new_app_error: f32,
    pub new_app_location_kind: f32,
    pub new_app_tick: f32,
    pub new_app_interactive_note: f32,
    /// The heading of the model picker and the template dialogs.
    pub title: f32,
    pub subtitle: f32,
    pub picker_row_heading: f32,
    pub picker_description: f32,
    pub picker_hint: f32,
    pub template_name: f32,
    pub template_row_name: f32,
    pub template_delete_label: f32,
    /// The labels on the Cancel, Retry and Save controls in the template
    /// dialogs.
    pub template_button_label: f32,
    pub template_hint: f32,
    pub template_error: f32,
}

impl DialogTypography {
    pub const ORIGINAL: Self = Self {
        archive_heading: 19.0,
        archive_text: 12.0,
        archive_hint: 11.0,
        new_app_field: 13.0,
        new_app_label: 11.0,
        new_app_create_label: 13.0,
        new_app_error: 11.0,
        new_app_location_kind: 11.0,
        new_app_tick: 11.0,
        new_app_interactive_note: 11.0,
        title: 21.0,
        subtitle: 13.0,
        picker_row_heading: 11.0,
        picker_description: 11.0,
        picker_hint: 11.0,
        template_name: 14.0,
        template_row_name: 14.0,
        template_delete_label: 11.5,
        template_button_label: 12.0,
        template_hint: 11.0,
        template_error: 12.0,
    };
}

/// The corners and the sizes of round marks, in logical pixels of the dialogs.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogShape {
    /// The corner of the archive question's two answers, which their hover lift
    /// follows.
    pub archive_button: i32,
    /// The corner of the interactive-session box; its fill rounds one less.
    pub new_app_checkbox: i32,
    /// The corner of the New App fields and location box; fills round one less.
    pub new_app_field: i32,
    pub new_app_create: i32,
    /// The corner of a model tile; a highlighted tile's fill rounds two less.
    pub picker_tile: i32,
    pub picker_backend_dot: i32,
    pub template_row: i32,
    pub template_delete: i32,
    /// The corner of the Cancel, Retry and Save controls in the template
    /// dialogs.
    pub template_button: i32,
    /// The corner of the template message field; its fill rounds one less.
    pub template_message: i32,
    pub template_name_field: i32,
}

impl DialogShape {
    pub const ORIGINAL: Self = Self {
        archive_button: 10,
        new_app_checkbox: 5,
        new_app_field: 9,
        new_app_create: 10,
        picker_tile: 14,
        picker_backend_dot: 5,
        template_row: 10,
        template_delete: 8,
        template_button: 9,
        template_message: 9,
        template_name_field: 10,
    };
}

/// The layout distances of the dialogs, in logical pixels at the designed text
/// size.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DialogSpacing {
    pub archive_confirmation_button_height: i32,
    pub archive_confirmation_reasons_top: i32,
    pub archive_confirmation_reason_line_height: i32,
    pub archive_confirmation_hint_height: i32,
    /// Where the New App form's first field begins inside the picker card.
    pub new_app_form_top: i32,
    pub new_app_title_height: i32,
    pub new_app_field_gap: i32,
    pub new_app_line_height: i32,
    pub new_app_interactive_height: i32,
    pub new_app_create_width: i32,
    pub new_app_create_height: i32,
    pub new_app_location_width: i32,
    /// The narrowest the location box's dropped-down list is drawn.
    pub new_app_location_list_width: i32,
    /// The widest the model picker card is drawn.
    pub picker_card_width: i32,
    /// The tallest the model picker card is drawn.
    pub picker_card_height: i32,
    pub picker_options_top: i32,
    pub picker_option_height: i32,
    pub picker_footer_height: i32,
    /// The space between two rows of model tiles, holding the lower row's
    /// heading.
    pub picker_row_gap: i32,
    /// The widest the Save as template card is drawn.
    pub template_card_width: i32,
    /// The widest the template chooser card is drawn.
    pub template_chooser_card_width: i32,
    pub template_row_height: i32,
    pub template_delete_width: i32,
    pub template_field_height: i32,
    /// The height of the Cancel, Retry and Save controls in the template
    /// dialogs.
    pub template_dialog_button_height: i32,
    /// The card width from which the message pane stands beside the rows.
    pub template_preview_side_by_side_width: i32,
}

impl DialogSpacing {
    pub const ORIGINAL: Self = Self {
        archive_confirmation_button_height: 38,
        archive_confirmation_reasons_top: 96,
        archive_confirmation_reason_line_height: 18,
        archive_confirmation_hint_height: 26,
        new_app_form_top: 108,
        new_app_title_height: 34,
        new_app_field_gap: 30,
        new_app_line_height: 18,
        new_app_interactive_height: 20,
        new_app_create_width: 190,
        new_app_create_height: 34,
        new_app_location_width: 200,
        new_app_location_list_width: 320,
        picker_card_width: 680,
        picker_card_height: 660,
        picker_options_top: 104,
        picker_option_height: 90,
        picker_footer_height: 36,
        picker_row_gap: 26,
        template_card_width: 620,
        template_chooser_card_width: 860,
        template_row_height: 46,
        template_delete_width: 72,
        template_field_height: 42,
        template_dialog_button_height: 36,
        template_preview_side_by_side_width: 600,
    };
}

/// The pairs of this part's colours drawn one on the other, which every
/// shipped theme has to keep readable (`theme::readability`).
pub(in crate::appearance::theme) const PAIRS: &[Pair] = &[
    Pair::text("mutator.dialogs.title", "mutator.card.fill"),
    // A field's resting edge, the one thing that shows where the field is.
    Pair::mark("mutator.dialogs.field_edge", "mutator.card.fill"),
    Pair::text("mutator.dialogs.subtitle", "mutator.card.fill"),
    Pair::text("mutator.dialogs.picker_row_heading", "mutator.card.fill"),
    Pair::text("mutator.dialogs.picker_hint", "mutator.card.fill"),
    Pair::text("mutator.dialogs.new_app_label", "mutator.card.fill"),
    Pair::text("mutator.dialogs.new_app_error", "mutator.card.fill"),
    Pair::text(
        "mutator.dialogs.new_app_interactive_focus",
        "mutator.card.fill",
    ),
    Pair::text("mutator.dialogs.new_app_interactive", "mutator.card.fill"),
    Pair::text(
        "mutator.dialogs.new_app_interactive_note",
        "mutator.card.fill",
    ),
    Pair::text("mutator.dialogs.template_hint", "mutator.card.fill"),
    Pair::text("mutator.dialogs.archive_heading", "mutator.card.fill"),
    Pair::text("mutator.dialogs.archive_title", "mutator.card.fill"),
    Pair::text("mutator.dialogs.archive_reason", "mutator.card.fill"),
    Pair::text("mutator.dialogs.archive_hint", "mutator.card.fill"),
    Pair::mark("mutator.dialogs.field_focus_edge", "mutator.card.fill"),
    Pair::mark(
        "mutator.dialogs.new_app_checkbox_focus",
        "mutator.card.fill",
    ),
    Pair::mark("mutator.dialogs.new_app_checkbox_edge", "mutator.card.fill"),
    Pair::selection("mutator.dialogs.picker_tile_highlight", "mutator.card.fill"),
    Pair::selection("mutator.dialogs.template_row_selected", "mutator.card.fill"),
    Pair::selection(
        "mutator.dialogs.new_app_checkbox_checked",
        "mutator.card.fill",
    ),
    Pair::text(
        "mutator.dialogs.picker_headline",
        "mutator.dialogs.picker_tile",
    ),
    Pair::text(
        "mutator.dialogs.picker_headline",
        "mutator.dialogs.picker_tile_highlight",
    ),
    Pair::text(
        "mutator.dialogs.picker_subhead",
        "mutator.dialogs.picker_tile",
    ),
    Pair::text(
        "mutator.dialogs.picker_subhead",
        "mutator.dialogs.picker_tile_highlight",
    ),
    Pair::text(
        "mutator.dialogs.picker_description",
        "mutator.dialogs.picker_tile",
    ),
    Pair::text(
        "mutator.dialogs.picker_description",
        "mutator.dialogs.picker_tile_highlight",
    ),
    Pair::text(
        "mutator.dialogs.template_row_name",
        "mutator.dialogs.template_row",
    ),
    Pair::text(
        "mutator.dialogs.template_row_name",
        "mutator.dialogs.template_row_selected",
    ),
    Pair::text(
        "mutator.dialogs.template_delete_label",
        "mutator.dialogs.template_delete",
    ),
    Pair::text(
        "mutator.dialogs.template_chooser_button_label",
        "mutator.dialogs.template_button",
    ),
    Pair::inactive(
        "mutator.dialogs.template_retry_disabled",
        "mutator.dialogs.template_button",
    ),
    Pair::text(
        "mutator.dialogs.template_naming_button_label",
        "mutator.dialogs.template_button",
    ),
    Pair::text(
        "mutator.dialogs.template_naming_button_label",
        "mutator.dialogs.template_save",
    ),
    Pair::text(
        "mutator.dialogs.new_app_create_label",
        "mutator.dialogs.new_app_create",
    ),
    Pair::text(
        "mutator.dialogs.archive_button_label",
        "mutator.dialogs.archive_confirm",
    ),
    Pair::text(
        "mutator.dialogs.archive_button_label",
        "mutator.dialogs.archive_keep",
    ),
    Pair::mark(
        "mutator.dialogs.new_app_tick",
        "mutator.dialogs.new_app_checkbox_checked",
    ),
    Pair::inactive(
        "mutator.dialogs.template_name_placeholder",
        "mutator.field.fill",
    ),
    Pair::text("mutator.dialogs.template_name", "mutator.field.fill"),
    Pair::mark("mutator.dialogs.field_caret", "mutator.field.fill"),
    Pair::text("mutator.dialogs.new_app_field_notice", "mutator.field.fill"),
    Pair::mark("mutator.dialogs.new_app_chevron", "mutator.field.fill"),
    Pair::text("mutator.dialogs.template_name", "mutator.window.selection"),
    Pair::mark("mutator.dialogs.field_caret", "mutator.window.selection"),
    Pair::text("mutator.dialogs.new_app_location_kind", "mutator.menu.fill"),
    Pair::text(
        "mutator.dialogs.new_app_location_kind",
        "mutator.menu.hover",
    ),
];

/// This part's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(in crate::appearance::theme) const STATUS: &[Status] = &[];
