//! Theme roles for settings, including each surface's distinct Original values.

use super::super::Role;
use super::readability::{Pair, PairGroup, Status};
use super::{AccentRoles, Color};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsPalette {
    pub page_bluetooth_row_hovered: Color,
    pub page_bluetooth_row_edge: Color,
    pub page_bluetooth_section: Color,
    pub page_bluetooth_signal_on: Color,
    pub page_bluetooth_signal_off: Color,
    pub page_bluetooth_mark_remembered: Color,
    pub page_bluetooth_mark_nearby: Color,
    pub page_bluetooth_battery_good: Color,
    pub page_bluetooth_battery_low: Color,
    pub page_bluetooth_battery_empty: Color,
    pub page_bluetooth_accent: Color,
    pub page_bluetooth_row_selected: Color,
    pub page_keyboard_button_edge: Color,
    pub page_keyboard_row: Color,
    pub page_keyboard_row_hovered: Color,
    pub page_keyboard_row_edge: Color,
    pub page_keyboard_accent: Color,
    pub page_keyboard_accent_deep: Color,
    pub page_keyboard_button_pressed: Color,
    pub page_keyboard_row_selected: Color,
    pub page_keyrings_default_mark: Color,
    pub page_keyrings_row_hovered: Color,
    pub page_keyrings_row_edge: Color,
    pub page_keyrings_accent: Color,
    pub page_keyrings_row_selected: Color,
    pub page_mouse_well: Color,
    pub page_mouse_well_edge: Color,
    pub page_mouse_text_on_accent: Color,
    pub page_mouse_accent: Color,
    pub page_mouse_accent_deep: Color,
    pub page_mouse_button_edge: Color,
    pub page_mouse_device: Color,
    pub page_mouse_device_selected: Color,
    pub page_mouse_device_edge: Color,
    pub page_mouse_trail: Color,
    pub page_mouse_grid: Color,
    pub page_mouse_curve_idle: Color,
    pub page_network_row_hovered: Color,
    pub page_network_connecting: Color,
    pub page_network_connected: Color,
    pub page_network_limited: Color,
    pub page_network_failed: Color,
    pub page_network_idle: Color,
    pub page_network_unmanaged: Color,
    pub page_network_bar_unlit: Color,
    pub page_network_locked: Color,
    pub page_network_graph_floor: Color,
    pub page_network_graph_in: Color,
    pub page_network_graph_out: Color,
    pub page_network_row_selected: Color,
    pub page_network_row_focused: Color,
    pub page_sound_text_warning: Color,
    pub page_sound_text_success: Color,
    pub page_sound_fill_muted: Color,
    pub page_sound_fill_loud: Color,
    pub page_sound_card_focused_edge: Color,
    pub page_sound_card_default: Color,
    pub app_settings_background: Color,
    pub app_settings_sidebar: Color,
    pub app_settings_surface: Color,
    pub app_settings_surface_edge: Color,
    pub app_settings_divider: Color,
    pub app_settings_field_paper: Color,
    pub app_settings_field_edge: Color,
    pub app_settings_text: Color,
    pub app_settings_text_muted: Color,
    pub app_settings_text_strong: Color,
    pub app_settings_text_error: Color,
    pub app_settings_button_idle: Color,
    pub app_settings_button_disabled: Color,
    pub app_settings_accent: Color,
    pub app_settings_selection: Color,
    pub app_settings_pressed: Color,
    pub app_settings_focus: Color,
    pub page_startup_frame: Color,
    pub form_thumb: Color,
    pub form_notice: Color,
    pub form_notice_text: Color,
    pub preview_desktop: Color,
    pub preview_locked: Color,
    pub preview_scrim: Color,
    pub startup_status: Color,
}

impl SettingsPalette {
    pub const ORIGINAL: Self = Self {
        page_bluetooth_row_hovered: Color::from_argb(0xff232833),
        page_bluetooth_row_edge: Color::from_argb(0xff21262f),
        page_bluetooth_section: Color::from_argb(0xff9aa5b8),
        page_bluetooth_signal_on: Color::from_argb(0xffa8b4c8),
        page_bluetooth_signal_off: Color::from_argb(0xff2b313c),
        page_bluetooth_mark_remembered: Color::from_argb(0xff7b89a0),
        page_bluetooth_mark_nearby: Color::from_argb(0xff333b48),
        page_bluetooth_battery_good: Color::from_argb(0xff8fd9a8),
        page_bluetooth_battery_low: Color::from_argb(0xffe0b062),
        page_bluetooth_battery_empty: Color::from_argb(0xffff9b8f),
        page_bluetooth_accent: Color::from_argb(0xff74a9ff),
        page_bluetooth_row_selected: Color::from_argb(0xff353e52),
        page_keyboard_button_edge: Color::from_argb(0xff3a4453),
        page_keyboard_row: Color::from_argb(0xff1f242d),
        page_keyboard_row_hovered: Color::from_argb(0xff262c37),
        page_keyboard_row_edge: Color::from_argb(0xff232833),
        page_keyboard_accent: Color::from_argb(0xff89b2ff),
        page_keyboard_accent_deep: Color::from_argb(0xff30456b),
        page_keyboard_button_pressed: Color::from_argb(0xff364051),
        page_keyboard_row_selected: Color::from_argb(0xff374054),
        page_keyrings_default_mark: Color::from_argb(0xff6fb1f0),
        page_keyrings_row_hovered: Color::from_argb(0xff222833),
        page_keyrings_row_edge: Color::from_argb(0xff222833),
        page_keyrings_accent: Color::from_argb(0xffe0a350),
        page_keyrings_row_selected: Color::from_argb(0xff353e52),
        page_mouse_well: Color::from_argb(0xff10131a),
        page_mouse_well_edge: Color::from_argb(0xff2a313c),
        page_mouse_text_on_accent: Color::from_argb(0xff08161a),
        page_mouse_accent: Color::from_argb(0xff5b9cf0),
        page_mouse_accent_deep: Color::from_argb(0xff2a4466),
        page_mouse_button_edge: Color::from_argb(0xff39424f),
        page_mouse_device: Color::from_argb(0xff1e232c),
        page_mouse_device_selected: Color::from_argb(0xff343f4b),
        page_mouse_device_edge: Color::from_argb(0xff2c3541),
        page_mouse_trail: Color::from_argb(0xff59e4da),
        page_mouse_grid: Color::from_argb(0xff1e242e),
        page_mouse_curve_idle: Color::from_argb(0xff53637a),
        page_network_row_hovered: Color::from_argb(0xff242a35),
        page_network_connecting: Color::from_argb(0xff5b9cf0),
        page_network_connected: Color::from_argb(0xff62c98b),
        page_network_limited: Color::from_argb(0xffe0a44a),
        page_network_failed: Color::from_argb(0xffff6b5e),
        page_network_idle: Color::from_argb(0xff7f8b9e),
        page_network_unmanaged: Color::from_argb(0xff7f8899),
        page_network_bar_unlit: Color::from_argb(0xff313a49),
        page_network_locked: Color::from_argb(0xffcfa25e),
        page_network_graph_floor: Color::from_argb(0xff161a21),
        page_network_graph_in: Color::from_argb(0xff5b9cf0),
        page_network_graph_out: Color::from_argb(0xff62c98b),
        page_network_row_selected: Color::from_argb(0xff2f3e5b),
        page_network_row_focused: Color::from_argb(0xff6d90c8),
        page_sound_text_warning: Color::from_argb(0xffe0b062),
        page_sound_text_success: Color::from_argb(0xff8fd9a8),
        page_sound_fill_muted: Color::from_argb(0xff4a5364),
        page_sound_fill_loud: Color::from_argb(0xffc8925a),
        page_sound_card_focused_edge: Color::from_argb(0xff6d90c8),
        page_sound_card_default: Color::from_argb(0xff2f3948),
        app_settings_background: Color::from_argb(0xff16191f),
        app_settings_sidebar: Color::from_argb(0xff11141a),
        app_settings_surface: Color::from_argb(0xff1c212a),
        app_settings_surface_edge: Color::from_argb(0xff5b6270),
        app_settings_divider: Color::from_argb(0xff262c36),
        app_settings_field_paper: Color::from_argb(0xff0f1217),
        app_settings_field_edge: Color::from_argb(0xff616c7c),
        app_settings_text: Color::from_argb(0xffe8ecf4),
        app_settings_text_muted: Color::from_argb(0xffa2acbe),
        app_settings_text_strong: Color::from_argb(0xfff7faff),
        app_settings_text_error: Color::from_argb(0xffff9b8f),
        app_settings_button_idle: Color::from_argb(0xff272d38),
        app_settings_button_disabled: Color::from_argb(0xff1f2229),
        app_settings_accent: Color::from_argb(0xff5b9cf0),
        app_settings_selection: Color::from_argb(0xff2a4466),
        app_settings_pressed: Color::from_argb(0xff153053),
        app_settings_focus: Color::from_argb(0xff7fb0f5),
        page_startup_frame: Color::from_argb(0xff345577),
        form_thumb: Color::from_argb(0xff6f7d96),
        form_notice: Color::from_argb(0xff35262a),
        form_notice_text: Color::from_argb(0xffffced3),
        preview_desktop: Color::from_argb(0xff1f1f1f),
        preview_locked: Color::from_argb(0xff0d0d0d),
        preview_scrim: Color::from_argb(0xff000000),
        startup_status: Color::from_argb(0xffcfdecf),
    };
}

impl Default for SettingsPalette {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsShape {
    pub page_bluetooth_card_radius: i32,
    pub page_keyboard_radius: i32,
    pub page_keyrings_card_radius: i32,
    pub page_mouse_graph_radius: i32,
    pub page_mouse_radius: i32,
    pub page_network_radius: i32,
    pub page_sound_card_radius: i32,
    pub form_radius: i32,
    /// The map of screens on the Appearance page, and the ring inside a
    /// screen's tile while the keys are on it.
    pub page_appearance_map_radius: i32,
    pub page_appearance_focus_radius: i32,
    /// The saturated stripe beside the chosen row of a rail, and the mark
    /// saying a mouse setting was chosen rather than inherited.
    pub chosen_stripe_radius: i32,
    pub page_mouse_override_radius: i32,
    /// A page's row in the Settings sidebar, lit while it is chosen or
    /// pointed at.
    pub shell_row_radius: i32,
}

impl SettingsShape {
    pub const ORIGINAL: Self = Self {
        page_bluetooth_card_radius: 8,
        page_keyboard_radius: 5,
        page_keyrings_card_radius: 9,
        page_mouse_graph_radius: 4,
        page_mouse_radius: 6,
        page_network_radius: 4,
        page_sound_card_radius: 6,
        form_radius: 6,
        page_appearance_map_radius: 6,
        page_appearance_focus_radius: 3,
        chosen_stripe_radius: 1,
        page_mouse_override_radius: 4,
        shell_row_radius: 6,
    };
}

impl Default for SettingsShape {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsSpacing {
    pub page_appearance_row_height: i32,
    pub page_bluetooth_padding: i32,
    pub page_bluetooth_gap: i32,
    pub page_bluetooth_field_padding: i32,
    pub page_bluetooth_scrollbar_width: i32,
    pub page_bluetooth_header_height: i32,
    pub page_bluetooth_toolbar_height: i32,
    pub page_bluetooth_adapter_width: i32,
    pub page_bluetooth_search_width: i32,
    pub page_bluetooth_action_width: i32,
    pub page_bluetooth_forget_width: i32,
    pub page_bluetooth_filter_width: i32,
    pub page_bluetooth_check_size: i32,
    pub page_bluetooth_row_height: i32,
    pub page_bluetooth_section_height: i32,
    pub page_bluetooth_mark_size: i32,
    pub page_bluetooth_mark_column: i32,
    pub page_bluetooth_signal_width: i32,
    pub page_bluetooth_signal_height: i32,
    pub page_bluetooth_state_width: i32,
    pub page_bluetooth_battery_width: i32,
    pub page_bluetooth_actions_height: i32,
    pub page_bluetooth_spinner_size: i32,
    pub page_bluetooth_spinner_thickness: i32,
    pub page_keyboard_padding: i32,
    pub page_keyboard_gap: i32,
    pub page_keyboard_in_use_gap: i32,
    pub page_keyboard_scrollbar_width: i32,
    pub page_keyboard_field_padding: i32,
    pub page_keyboard_header_height: i32,
    pub page_keyboard_in_use_sizes: i32,
    pub page_keyboard_in_use_sizes_200: i32,
    pub page_keyboard_in_use_sizes_300: i32,
    pub page_keyboard_heading_height: i32,
    pub page_keyboard_in_use_height: i32,
    pub page_keyboard_remove_size: i32,
    pub page_keyboard_row_height: i32,
    pub page_keyrings_padding: i32,
    pub page_keyrings_gap: i32,
    pub page_keyrings_scrollbar_width: i32,
    pub page_keyrings_row_gap: i32,
    pub page_keyrings_field_padding: i32,
    pub page_keyrings_header_height: i32,
    pub page_keyrings_sidebar_sizes: i32,
    pub page_keyrings_sidebar_sizes_200: i32,
    pub page_keyrings_keyring_row_height: i32,
    pub page_keyrings_item_row_height: i32,
    pub page_keyrings_item_indent: i32,
    pub page_keyrings_keyring_label_height: i32,
    pub page_keyrings_mark_size: i32,
    pub page_keyrings_label_width: i32,
    pub page_keyrings_remove_size: i32,
    pub page_keyrings_attribute_key_width: i32,
    pub page_keyrings_reveal_width: i32,
    pub page_keyrings_save_width: i32,
    pub page_keyrings_dialog_width: i32,
    pub page_mouse_graph_inset: i32,
    pub page_mouse_header_height: i32,
    pub page_mouse_padding: i32,
    pub page_mouse_gap: i32,
    pub page_mouse_rail_width: i32,
    pub page_mouse_rail_least: i32,
    pub page_mouse_settings_least: i32,
    pub page_mouse_device_height: i32,
    pub page_mouse_device_gap: i32,
    pub page_mouse_device_glyph: i32,
    pub page_mouse_card_padding: i32,
    pub page_mouse_card_heading: i32,
    pub page_mouse_speed_card_height: i32,
    pub page_mouse_step_size: i32,
    pub page_mouse_acceleration_card_height: i32,
    pub page_mouse_graph_height: i32,
    pub page_mouse_graph_caption: i32,
    pub page_mouse_switch_height: i32,
    pub page_mouse_switch_padding: i32,
    pub page_mouse_switch_gap: i32,
    pub page_mouse_segment_width: i32,
    pub page_mouse_switch_explanation: i32,
    pub page_mouse_practice_min_height: i32,
    pub page_mouse_lamp_width: i32,
    pub page_mouse_lamp_height: i32,
    pub page_mouse_lamp_min_height: i32,
    pub page_mouse_lamp_gap: i32,
    pub page_mouse_wheel_reading_width: i32,
    pub page_network_gap: i32,
    pub page_network_scrollbar_width: i32,
    pub page_network_margin: i32,
    pub page_network_toolbar_height: i32,
    pub page_network_sidebar_sizes: i32,
    pub page_network_sidebar_sizes_180: i32,
    pub page_network_sidebar_sizes_380: i32,
    pub page_network_device_row_height: i32,
    pub page_network_network_row_height: i32,
    pub page_network_sheet_width: i32,
    pub page_printers_row_height: i32,
    pub page_sound_gap: i32,
    pub page_sound_padding: i32,
    pub page_sound_badge_padding: i32,
    pub page_sound_badge_height: i32,
    pub page_sound_badge_gap: i32,
    pub page_sound_chip_gap: i32,
    pub page_sound_scrollbar_width: i32,
    pub page_sound_wheel_percent: i32,
    pub page_sound_step_percent: i32,
    pub page_sound_coarse_step_percent: i32,
    pub page_sound_balance_range: i32,
    pub page_sound_toolbar_height: i32,
    pub page_sound_notice: i32,
    pub page_sound_chip_max_width: i32,
    pub page_sound_swatch_width: i32,
    pub page_sound_reading_width: i32,
    pub page_sound_wheel_rows: i32,
    pub page_startup_row_height: i32,
    pub page_startup_margin: i32,
    pub page_startup_scrollbar_gap: i32,
    pub page_startup_scrollbar_width: i32,
    pub page_startup_list_gap: i32,
    pub page_startup_detail_gap: i32,
    pub page_startup_list_sizes: i32,
    pub page_startup_list_sizes_180: i32,
    pub page_startup_list_sizes_320: i32,
    pub form_margin: i32,
}

impl SettingsSpacing {
    pub const ORIGINAL: Self = Self {
        page_appearance_row_height: 36,
        page_bluetooth_padding: 14,
        page_bluetooth_gap: 10,
        page_bluetooth_field_padding: 8,
        page_bluetooth_scrollbar_width: 8,
        page_bluetooth_header_height: 52,
        page_bluetooth_toolbar_height: 46,
        page_bluetooth_adapter_width: 116,
        page_bluetooth_search_width: 152,
        page_bluetooth_action_width: 132,
        page_bluetooth_forget_width: 96,
        page_bluetooth_filter_width: 240,
        page_bluetooth_check_size: 16,
        page_bluetooth_row_height: 46,
        page_bluetooth_section_height: 26,
        page_bluetooth_mark_size: 10,
        page_bluetooth_mark_column: 30,
        page_bluetooth_signal_width: 26,
        page_bluetooth_signal_height: 16,
        page_bluetooth_state_width: 108,
        page_bluetooth_battery_width: 52,
        page_bluetooth_actions_height: 52,
        page_bluetooth_spinner_size: 16,
        page_bluetooth_spinner_thickness: 2,
        page_keyboard_padding: 14,
        page_keyboard_gap: 10,
        page_keyboard_in_use_gap: 6,
        page_keyboard_scrollbar_width: 8,
        page_keyboard_field_padding: 9,
        page_keyboard_header_height: 58,
        page_keyboard_in_use_sizes: 316,
        page_keyboard_in_use_sizes_200: 200,
        page_keyboard_in_use_sizes_300: 300,
        page_keyboard_heading_height: 22,
        page_keyboard_in_use_height: 42,
        page_keyboard_remove_size: 22,
        page_keyboard_row_height: 28,
        page_keyrings_padding: 14,
        page_keyrings_gap: 8,
        page_keyrings_scrollbar_width: 8,
        page_keyrings_row_gap: 8,
        page_keyrings_field_padding: 8,
        page_keyrings_header_height: 46,
        page_keyrings_sidebar_sizes: 292,
        page_keyrings_sidebar_sizes_200: 200,
        page_keyrings_keyring_row_height: 42,
        page_keyrings_item_row_height: 26,
        page_keyrings_item_indent: 22,
        page_keyrings_keyring_label_height: 18,
        page_keyrings_mark_size: 16,
        page_keyrings_label_width: 96,
        page_keyrings_remove_size: 22,
        page_keyrings_attribute_key_width: 150,
        page_keyrings_reveal_width: 76,
        page_keyrings_save_width: 104,
        page_keyrings_dialog_width: 400,
        page_mouse_graph_inset: 6,
        page_mouse_header_height: 62,
        page_mouse_padding: 16,
        page_mouse_gap: 12,
        page_mouse_rail_width: 236,
        page_mouse_rail_least: 180,
        page_mouse_settings_least: 400,
        page_mouse_device_height: 60,
        page_mouse_device_gap: 8,
        page_mouse_device_glyph: 34,
        page_mouse_card_padding: 12,
        page_mouse_card_heading: 18,
        page_mouse_speed_card_height: 104,
        page_mouse_step_size: 28,
        page_mouse_acceleration_card_height: 228,
        page_mouse_graph_height: 118,
        page_mouse_graph_caption: 14,
        page_mouse_switch_height: 80,
        page_mouse_switch_padding: 10,
        page_mouse_switch_gap: 8,
        page_mouse_segment_width: 96,
        page_mouse_switch_explanation: 16,
        page_mouse_practice_min_height: 110,
        page_mouse_lamp_width: 84,
        page_mouse_lamp_height: 26,
        page_mouse_lamp_min_height: 14,
        page_mouse_lamp_gap: 6,
        page_mouse_wheel_reading_width: 140,
        page_network_gap: 8,
        page_network_scrollbar_width: 8,
        page_network_margin: 12,
        page_network_toolbar_height: 46,
        page_network_sidebar_sizes: 264,
        page_network_sidebar_sizes_180: 180,
        page_network_sidebar_sizes_380: 380,
        page_network_device_row_height: 56,
        page_network_network_row_height: 38,
        page_network_sheet_width: 400,
        page_printers_row_height: 44,
        page_sound_gap: 8,
        page_sound_padding: 12,
        page_sound_badge_padding: 6,
        page_sound_badge_height: 16,
        page_sound_badge_gap: 6,
        page_sound_chip_gap: 4,
        page_sound_scrollbar_width: 10,
        page_sound_wheel_percent: 4,
        page_sound_step_percent: 2,
        page_sound_coarse_step_percent: 10,
        page_sound_balance_range: 200,
        page_sound_toolbar_height: 44,
        page_sound_notice: 26,
        page_sound_chip_max_width: 220,
        page_sound_swatch_width: 22,
        page_sound_reading_width: 52,
        page_sound_wheel_rows: 48,
        page_startup_row_height: 36,
        page_startup_margin: 16,
        page_startup_scrollbar_gap: 2,
        page_startup_scrollbar_width: 14,
        page_startup_list_gap: 8,
        page_startup_detail_gap: 13,
        page_startup_list_sizes: 302,
        page_startup_list_sizes_180: 180,
        page_startup_list_sizes_320: 320,
        form_margin: 28,
    };
}

impl Default for SettingsSpacing {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsTypography {
    pub page_bluetooth_title_size: f32,
    pub page_bluetooth_text_size: f32,
    pub page_bluetooth_small_size: f32,
    pub page_bluetooth_name_size: f32,
    pub page_keyboard_title_size: f32,
    pub page_keyboard_text_size: f32,
    pub page_keyboard_small_size: f32,
    pub page_keyrings_title_size: f32,
    pub page_keyrings_text_size: f32,
    pub page_keyrings_small_size: f32,
    pub page_network_text_size: f32,
    pub page_network_small_size: f32,
    pub page_network_title_size: f32,
    pub page_printers_text_size: f32,
    pub page_sound_title_text_size: f32,
}

impl SettingsTypography {
    pub const ORIGINAL: Self = Self {
        page_bluetooth_title_size: 18.0,
        page_bluetooth_text_size: 13.5,
        page_bluetooth_small_size: 11.5,
        page_bluetooth_name_size: 14.5,
        page_keyboard_title_size: 19.0,
        page_keyboard_text_size: 13.5,
        page_keyboard_small_size: 11.5,
        page_keyrings_title_size: 18.0,
        page_keyrings_text_size: 13.5,
        page_keyrings_small_size: 11.5,
        page_network_text_size: 13.0,
        page_network_small_size: 11.5,
        page_network_title_size: 20.0,
        page_printers_text_size: 15.0,
        page_sound_title_text_size: 15.0,
    };
}

impl Default for SettingsTypography {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsElevation {}

impl SettingsElevation {
    pub const ORIGINAL: Self = Self {};
}

impl Default for SettingsElevation {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

impl SettingsPalette {
    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.page_bluetooth_accent = accent.recolor(self.page_bluetooth_accent, Role::Accent);
        self.page_bluetooth_row_selected =
            accent.recolor(self.page_bluetooth_row_selected, Role::Selection);
        self.page_keyboard_accent = accent.recolor(self.page_keyboard_accent, Role::Accent);
        self.page_keyboard_accent_deep =
            accent.recolor(self.page_keyboard_accent_deep, Role::Selection);
        self.page_keyboard_button_pressed =
            accent.recolor(self.page_keyboard_button_pressed, Role::PressedControl);
        self.page_keyboard_row_selected =
            accent.recolor(self.page_keyboard_row_selected, Role::Selection);
        self.page_keyrings_accent = accent.recolor(self.page_keyrings_accent, Role::Accent);
        self.page_keyrings_row_selected =
            accent.recolor(self.page_keyrings_row_selected, Role::Selection);
        self.page_mouse_text_on_accent =
            accent.recolor(self.page_mouse_text_on_accent, Role::OnAccent);
        self.page_mouse_accent = accent.recolor(self.page_mouse_accent, Role::Accent);
        self.page_mouse_accent_deep =
            accent.recolor(self.page_mouse_accent_deep, Role::ActiveControl);
        self.page_mouse_device_selected =
            accent.recolor(self.page_mouse_device_selected, Role::Selection);
        self.page_mouse_trail = accent.recolor(self.page_mouse_trail, Role::Accent);
        self.page_network_row_selected =
            accent.recolor(self.page_network_row_selected, Role::Selection);
        self.page_network_row_focused = accent.recolor(self.page_network_row_focused, Role::Focus);
        self.page_sound_card_focused_edge =
            accent.recolor(self.page_sound_card_focused_edge, Role::Focus);
        self.page_sound_card_default =
            accent.recolor(self.page_sound_card_default, Role::Selection);
        self.app_settings_accent = accent.recolor(self.app_settings_accent, Role::Accent);
        self.app_settings_selection = accent.recolor(self.app_settings_selection, Role::Selection);
        self.app_settings_pressed = accent.recolor(self.app_settings_pressed, Role::PressedControl);
        self.app_settings_focus = accent.recolor(self.app_settings_focus, Role::Focus);
        self.page_startup_frame = accent.recolor(self.page_startup_frame, Role::Selection);
    }
}

const PAGE_GROUNDS: &[&str] = &[
    "settings.app_settings_background",
    "settings.app_settings_surface",
];

const NETWORK_STATES: &[&str] = &[
    "settings.page_network_connected",
    "settings.page_network_connecting",
    "settings.page_network_limited",
    "settings.page_network_failed",
    "settings.page_network_idle",
    "settings.page_network_unmanaged",
];

const BLUETOOTH_ROWS: &[&str] = &[
    "settings.app_settings_surface",
    "settings.page_bluetooth_row_selected",
    "settings.page_bluetooth_row_hovered",
];

pub(super) const PAIRS: &[Pair] = &[
    Pair::text("widgets.shared_text", "settings.app_settings_sidebar"),
    Pair::mark("widgets.shared_text_muted", "settings.app_settings_sidebar"),
    Pair::mark(
        "settings.app_settings_surface_edge",
        "settings.app_settings_sidebar",
    ),
    Pair::selection(
        "settings.app_settings_selection",
        "settings.app_settings_field_paper",
    ),
    Pair::mark(
        "settings.app_settings_text_muted",
        "settings.app_settings_field_paper",
    ),
    Pair::text(
        "widgets.shared_text_muted",
        "settings.app_settings_field_paper",
    ),
    Pair::text(
        "widgets.shared_text_strong",
        "settings.app_settings_background",
    ),
    Pair::mark(
        "widgets.shared_text_strong",
        "settings.app_settings_surface",
    ),
    Pair::mark("widgets.choice_accent", "settings.app_settings_background"),
    Pair::mark(
        "widgets.shared_field_edge_focused",
        "settings.app_settings_background",
    ),
    Pair::inactive(
        "settings.app_settings_text_muted",
        "widgets.shared_button_disabled",
    ),
    Pair::text("settings.form_notice_text", "settings.form_notice"),
    Pair::mark("settings.form_thumb", "settings.app_settings_surface"),
    Pair::selection(
        "settings.page_mouse_device_selected",
        "settings.app_settings_surface",
    ),
    Pair::text(
        "settings.page_mouse_accent",
        "settings.app_settings_surface",
    ),
    Pair::mark("settings.page_mouse_trail", "settings.page_mouse_well"),
    Pair::text(
        "settings.page_mouse_text_on_accent",
        "settings.page_mouse_accent",
    ),
    Pair::text(
        "settings.page_network_connected",
        "settings.app_settings_surface",
    ),
    Pair::text(
        "settings.page_network_limited",
        "settings.app_settings_surface",
    ),
    Pair::text(
        "settings.app_settings_text",
        "settings.page_network_row_hovered",
    ),
    Pair::text(
        "settings.app_settings_text_strong",
        "settings.page_network_row_selected",
    ),
    Pair::inactive(
        "widgets.shared_text_disabled",
        "settings.page_network_graph_floor",
    ),
    Pair::mark(
        "settings.page_bluetooth_accent",
        "settings.app_settings_background",
    ),
    Pair::text(
        "settings.page_bluetooth_section",
        "settings.app_settings_surface",
    ),
    Pair::selection(
        "settings.page_bluetooth_row_selected",
        "settings.app_settings_surface",
    ),
    Pair::selection(
        "settings.page_keyboard_accent_deep",
        "settings.app_settings_background",
    ),
    Pair::text(
        "settings.page_keyboard_accent",
        "settings.app_settings_surface",
    ),
    Pair::selection(
        "settings.page_keyboard_row_selected",
        "settings.page_keyboard_row",
    ),
    Pair::text(
        "settings.page_keyrings_accent",
        "settings.app_settings_surface",
    ),
    Pair::selection(
        "settings.page_keyrings_row_selected",
        "settings.app_settings_surface",
    ),
    Pair::selection(
        "settings.page_sound_card_default",
        "settings.app_settings_background",
    ),
    Pair::mark(
        "settings.page_sound_card_focused_edge",
        "settings.app_settings_background",
    ),
    Pair::mark("widgets.shared_text", "settings.page_sound_card_default"),
    Pair::inactive(
        "widgets.shared_text_disabled",
        "settings.page_sound_card_default",
    ),
    Pair::mark("settings.page_sound_fill_loud", "widgets.shared_field"),
    Pair::inactive("settings.page_sound_fill_muted", "widgets.shared_field"),
    Pair::selection(
        "settings.page_startup_frame",
        "settings.app_settings_background",
    ),
    Pair::text("settings.app_settings_text", "settings.page_startup_frame"),
    Pair::text(
        "settings.startup_status",
        "settings.app_settings_background",
    ),
    Pair::text("widgets.shared_text_strong", "settings.preview_locked"),
];

pub(super) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::text(
        &[
            "settings.app_settings_text",
            "settings.app_settings_text_muted",
        ],
        &[
            "settings.app_settings_sidebar",
            "settings.app_settings_pressed",
            "settings.app_settings_background",
            "settings.app_settings_surface",
            "widgets.shared_dialog",
        ],
    ),
    PairGroup::text(
        &["settings.app_settings_text_strong"],
        &[
            "settings.app_settings_selection",
            "settings.app_settings_background",
            "settings.app_settings_surface",
        ],
    ),
    PairGroup::text(
        &["settings.app_settings_text"],
        &[
            "settings.app_settings_field_paper",
            "settings.app_settings_selection",
        ],
    ),
    PairGroup::selection(
        &[
            "widgets.shared_row_selected",
            "settings.app_settings_selection",
        ],
        &["settings.app_settings_sidebar"],
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text_error",
            "widgets.shared_text",
            "widgets.shared_text_muted",
            "widgets.shared_text_error",
        ],
        PAGE_GROUNDS,
    ),
    PairGroup::selection(&["widgets.tabs_chosen_face"], PAGE_GROUNDS).cued("widgets.tabs_accent"),
    PairGroup::mark(
        &["widgets.shared_row_focused"],
        &[
            "settings.app_settings_sidebar",
            "settings.app_settings_background",
            "settings.app_settings_surface",
        ],
    ),
    PairGroup::mark(
        &["settings.app_settings_focus"],
        &[
            "settings.app_settings_background",
            "settings.app_settings_sidebar",
            "settings.app_settings_surface",
            "widgets.shared_dialog",
        ],
    ),
    PairGroup::mark(
        &["settings.app_settings_accent"],
        &[
            "settings.app_settings_selection",
            "settings.app_settings_background",
            "settings.app_settings_field_paper",
        ],
    ),
    // Tab accents and a field's and a check box's resting edge, the one thing
    // that shows where the control is.
    PairGroup::mark(
        &[
            "widgets.tabs_accent",
            "settings.app_settings_field_edge",
            "widgets.shared_field_edge",
        ],
        PAGE_GROUNDS,
    ),
    PairGroup::inactive(&["widgets.shared_text_disabled"], PAGE_GROUNDS),
    PairGroup::text(
        &[
            "settings.app_settings_text",
            "settings.app_settings_text_muted",
            "settings.app_settings_text_error",
        ],
        &[
            "settings.page_mouse_device",
            "settings.page_mouse_device_selected",
        ],
    ),
    PairGroup::mark(
        &["settings.page_mouse_accent"],
        &[
            "settings.page_mouse_device",
            "settings.page_mouse_device_selected",
            "settings.page_mouse_well",
        ],
    ),
    PairGroup::text(
        &["settings.app_settings_text_muted"],
        &[
            "settings.page_mouse_well",
            "settings.app_settings_button_disabled",
        ],
    ),
    PairGroup::selection(&["settings.page_network_row_selected"], PAGE_GROUNDS),
    PairGroup::text(NETWORK_STATES, &["settings.app_settings_background"]),
    PairGroup::mark(
        &[
            "settings.page_network_connecting",
            "settings.page_network_failed",
            "settings.page_network_idle",
            "settings.page_network_unmanaged",
        ],
        &["settings.app_settings_surface"],
    ),
    PairGroup::mark(
        NETWORK_STATES,
        &[
            "settings.page_network_row_selected",
            "settings.page_network_row_hovered",
        ],
    ),
    PairGroup::mark(
        &["settings.page_network_row_focused"],
        &[
            "settings.page_network_row_selected",
            "settings.app_settings_background",
        ],
    ),
    PairGroup::text(
        &["settings.app_settings_text_muted"],
        &[
            "settings.page_network_row_selected",
            "settings.page_network_row_hovered",
        ],
    ),
    PairGroup::mark(
        &[
            "settings.page_network_graph_in",
            "settings.page_network_graph_out",
        ],
        &[
            "settings.page_network_graph_floor",
            "settings.app_settings_surface",
        ],
    ),
    PairGroup::mark(
        &["settings.page_network_locked"],
        &[
            "settings.app_settings_background",
            "settings.page_network_row_hovered",
            "settings.page_network_row_selected",
        ],
    ),
    PairGroup::text(
        &[
            "settings.page_bluetooth_accent",
            "settings.page_bluetooth_battery_good",
            "settings.page_bluetooth_battery_low",
            "settings.page_bluetooth_battery_empty",
        ],
        BLUETOOTH_ROWS,
    ),
    PairGroup::mark(
        &[
            "settings.page_bluetooth_mark_remembered",
            "settings.page_bluetooth_signal_on",
        ],
        BLUETOOTH_ROWS,
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text_strong",
            "settings.app_settings_text_muted",
        ],
        &[
            "settings.page_bluetooth_row_selected",
            "settings.page_bluetooth_row_hovered",
        ],
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text",
            "settings.page_keyboard_accent",
        ],
        &["settings.page_keyboard_accent_deep"],
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text",
            "settings.app_settings_text_muted",
        ],
        &["settings.app_settings_button_idle"],
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text",
            "settings.page_keyboard_accent",
            "settings.app_settings_text_muted",
        ],
        &[
            "settings.page_keyboard_row",
            "settings.page_keyboard_row_selected",
            "settings.page_keyboard_row_hovered",
            "settings.page_keyboard_button_pressed",
        ],
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text",
            "settings.app_settings_text_strong",
            "settings.app_settings_text_muted",
            "settings.page_keyrings_accent",
        ],
        &[
            "settings.page_keyrings_row_selected",
            "settings.page_keyrings_row_hovered",
        ],
    ),
    PairGroup::mark(
        &["settings.page_keyrings_default_mark"],
        &[
            "settings.app_settings_surface",
            "settings.page_keyrings_row_selected",
            "settings.page_keyrings_row_hovered",
        ],
    ),
    PairGroup::text(
        &[
            "settings.app_settings_text_strong",
            "settings.app_settings_text_muted",
            "settings.app_settings_text",
        ],
        &["settings.page_sound_card_default"],
    ),
    PairGroup::text(
        &[
            "settings.page_sound_text_success",
            "settings.page_sound_text_warning",
        ],
        &["settings.app_settings_button_disabled"],
    ),
];

pub(super) const STATUS: &[Status] = &[
    Status {
        warning: Some("settings.page_network_limited"),
        error: Some("settings.page_network_failed"),
        success: Some("settings.page_network_connected"),
        accent: "settings.app_settings_accent",
    },
    Status {
        warning: Some("settings.page_bluetooth_battery_low"),
        error: Some("settings.page_bluetooth_battery_empty"),
        success: Some("settings.page_bluetooth_battery_good"),
        accent: "settings.page_bluetooth_accent",
    },
    // Sound: a muted device's badge, a refusal in the notice, and a playing or default device.
    Status {
        warning: Some("settings.page_sound_text_warning"),
        error: Some("widgets.shared_text_error"),
        success: Some("settings.page_sound_text_success"),
        accent: "settings.app_settings_accent",
    },
];
