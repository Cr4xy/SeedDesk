//! Theme roles for widgets, including each surface's distinct Original values.

use super::super::{contrast_ratio, Role};
use super::readability::{Distinct, Pair, PairGroup, Status, MARK, TEXT};
use super::{AccentRoles, Color};
use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetPalette {
    pub app_stopwatch_tray_ringing: Color,
    pub app_stopwatch_tray_running: Color,
    pub app_file_explorer_tray_busy: Color,

    pub app_calculator_panel: Color,
    pub app_calculator_text_faint: Color,
    pub app_calculator_answer: Color,
    pub app_calculator_key_operator: Color,
    pub app_calculator_key_name_text: Color,
    pub app_calculator_plot_background: Color,
    pub app_calculator_plot_edge: Color,
    pub app_calculator_grid: Color,
    pub app_calculator_axis: Color,
    pub app_calculator_crosshair: Color,
    pub app_calculator_readout: Color,
    pub app_calculator_readout_edge: Color,
    pub app_calculator_history_line: Color,
    pub app_calculator_history_hovered: Color,
    pub app_calculator_key_pressed: Color,
    pub app_calculator_key_operator_pressed: Color,
    pub app_calculator_key_accent: Color,
    pub app_hardware_inspector_panel: Color,
    pub app_hardware_inspector_group: Color,
    pub app_hardware_inspector_group_header: Color,
    pub app_hardware_inspector_bar_track: Color,
    pub app_hardware_inspector_bar_low: Color,
    pub app_hardware_inspector_bar_middle: Color,
    pub app_hardware_inspector_bar_high: Color,
    pub app_hardware_inspector_text_selected: Color,
    pub app_seedterm_tab_active: Color,
    pub app_seedterm_palette: Color,
    pub app_seedterm_foreground: Color,
    pub app_seedterm_cursor: Color,
    pub app_stopwatch_panel: Color,
    pub app_stopwatch_running: Color,
    pub app_stopwatch_stopped: Color,
    pub app_stopwatch_pending: Color,
    pub app_stopwatch_pending_deep: Color,
    pub app_stopwatch_closing: Color,
    pub app_stopwatch_rung: Color,
    pub app_stopwatch_dial_track: Color,
    pub app_stopwatch_dial_tick: Color,
    pub app_stopwatch_dial_tick_strong: Color,
    pub app_stopwatch_lap_alternate: Color,
    pub app_stopwatch_lap_quickest: Color,
    pub app_stopwatch_lap_slowest: Color,
    pub app_stopwatch_tile_picked: Color,
    pub app_stopwatch_tile_hovered: Color,
    pub app_task_manager_heat_low: Color,
    pub app_task_manager_heat_middle: Color,
    pub app_task_manager_heat_high: Color,
    pub app_task_manager_field: Color,
    pub app_task_manager_graph_background: Color,
    pub app_task_manager_graph_grid: Color,
    /// The columns of a history graph, under their [`Self::app_task_manager_graph_line`] top edge.
    /// A theme file that leaves out this role or the next three takes the values
    /// [`read_palette`] chooses for its grounds.
    #[serde(default = "left_out")]
    pub app_task_manager_graph_fill: Color,
    #[serde(default = "left_out")]
    pub app_task_manager_graph_line: Color,
    /// Both the line on the network graph and the small reading beside it.
    #[serde(default = "left_out")]
    pub app_task_manager_network_receive: Color,
    #[serde(default = "left_out")]
    pub app_task_manager_network_send: Color,
    pub app_task_manager_process_legend: Color,
    pub app_task_manager_process_legend_alternate: Color,
    pub app_task_manager_meter_on: Color,
    pub app_task_manager_meter_off: Color,
    pub app_task_manager_tab_accent: Color,
    pub app_task_manager_graph_selected: Color,
    pub shared_background: Color,
    pub shared_chrome: Color,
    pub shared_divider: Color,
    pub shared_row_hovered: Color,
    pub shared_row_alternate: Color,
    pub shared_tile: Color,
    pub shared_tile_edge: Color,
    pub shared_tile_hovered: Color,
    pub shared_paper: Color,
    pub shared_page_mark: Color,
    pub shared_text: Color,
    pub shared_text_muted: Color,
    pub shared_text_strong: Color,
    pub shared_text_error: Color,
    pub shared_text_success: Color,
    pub shared_link: Color,
    pub shared_quote_bar: Color,
    pub shared_button_idle: Color,
    pub shared_button_disabled: Color,
    pub shared_button_edge: Color,
    pub shared_button_danger: Color,
    pub shared_button_danger_pressed: Color,
    pub shared_field: Color,
    pub shared_field_edge: Color,
    pub shared_caret: Color,
    pub shared_scroll_track: Color,
    pub shared_scroll_thumb: Color,
    pub shared_bevel_light: Color,
    pub shared_bevel_shadow: Color,
    pub shared_text_disabled: Color,
    pub shared_dialog: Color,
    pub shared_dialog_edge: Color,
    pub shared_scrim: Color,
    pub shared_progress_track: Color,
    pub shared_locked: Color,
    pub shared_unlocked: Color,
    pub shared_row_selected: Color,
    pub shared_row_focused: Color,
    pub shared_text_directory: Color,
    pub shared_button_pressed: Color,
    pub shared_button_primary: Color,
    pub shared_button_primary_pressed: Color,
    pub shared_field_edge_focused: Color,
    pub shared_field_selection: Color,
    pub shared_button_pushed: Color,
    pub shared_progress: Color,
    pub shared_drop_target: Color,
    pub shared_drop_edge: Color,
    pub table_bevelled_ground: Color,
    pub table_bevelled_alternate: Color,
    pub table_bevelled_hovered: Color,
    pub table_bevelled_heading: Color,
    pub table_bevelled_heading_hovered: Color,
    pub table_bevelled_sort: Color,
    pub table_bevelled_heading_pressed: Color,
    pub table_bevelled_selected: Color,
    pub table_bevelled_selected_ink: Color,
    pub tabs_bevelled_tab: Color,
    pub tabs_document_ground: Color,
    pub tabs_separator: Color,
    pub tabs_accent: Color,
    pub find_bar_match: Color,
    pub find_bar_match_current: Color,
    pub chart_grid: Color,
    pub chart_axis: Color,
    pub chart_label: Color,
    pub chart_guide: Color,
    pub chart_face: Color,
    pub chart_bevelled_grid: Color,
    pub chart_bevelled_axis: Color,
    pub slider_playhead: Color,
    pub choice_accent: Color,
    pub colour_picker_swatch_check_light: Color,
    pub colour_picker_swatch_check_dark: Color,
    pub app_notepad_view_faint_text: Color,
    pub app_notepad_view_notice: Color,
    pub app_notepad_view_modified: Color,
    pub app_notepad_view_word_match: Color,
    pub app_paint_view_well: Color,
    pub app_paint_view_ants_light: Color,
    pub app_paint_view_ants_dark: Color,
    pub app_paint_view_chosen_color: Color,
    pub app_paint_pictures_check_light: Color,
    pub app_paint_pictures_check_dark: Color,
    pub picker_dark_mark: Color,
    pub picker_light_mark: Color,
    pub tray_label: Color,
    pub calculator_settling_wash: Color,
    pub stopwatch_shade_ground: Color,
    pub tabs_chosen_face: Color,
    /// The badge on a tray icon counting or reading something out, and the
    /// badge of one asking to be looked at.
    pub tray_badge: Color,
    pub tray_badge_attention: Color,
}

impl WidgetPalette {
    pub const ORIGINAL: Self = Self {
        app_stopwatch_tray_ringing: Color::from_argb(0xffb43d25),
        app_stopwatch_tray_running: Color::from_argb(0xff2468bd),
        app_file_explorer_tray_busy: Color::from_argb(0xff2468bd),

        app_calculator_panel: Color::from_argb(0xff14171d),
        app_calculator_text_faint: Color::from_argb(0xff7d869a),
        app_calculator_answer: Color::from_argb(0xffffd08a),
        app_calculator_key_operator: Color::from_argb(0xff333c4d),
        app_calculator_key_name_text: Color::from_argb(0xff9fc4ff),
        app_calculator_plot_background: Color::from_argb(0xff0e1116),
        app_calculator_plot_edge: Color::from_argb(0xff2e3543),
        app_calculator_grid: Color::from_argb(0xff1d222b),
        app_calculator_axis: Color::from_argb(0xff4a566b),
        app_calculator_crosshair: Color::from_argb(0xff44506a),
        app_calculator_readout: Color::from_argb(0xff1a1f29),
        app_calculator_readout_edge: Color::from_argb(0xff2e3543),
        app_calculator_history_line: Color::from_argb(0xff171b22),
        app_calculator_history_hovered: Color::from_argb(0xff222834),
        app_calculator_key_pressed: Color::from_argb(0xff232833),
        app_calculator_key_operator_pressed: Color::from_argb(0xff2a3140),
        app_calculator_key_accent: Color::from_argb(0xff6d90c8),
        app_hardware_inspector_panel: Color::from_argb(0xff14171d),
        app_hardware_inspector_group: Color::from_argb(0xff1a1e26),
        app_hardware_inspector_group_header: Color::from_argb(0xff262b35),
        app_hardware_inspector_bar_track: Color::from_argb(0xff0e1116),
        app_hardware_inspector_bar_low: Color::from_argb(0xff3ad46a),
        app_hardware_inspector_bar_middle: Color::from_argb(0xffe6c777),
        app_hardware_inspector_bar_high: Color::from_argb(0xffff7d5c),
        app_hardware_inspector_text_selected: Color::from_argb(0xffffffff),
        app_seedterm_tab_active: Color::from_argb(0xff1b1e24),
        app_seedterm_palette: Color::from_argb(0xff2b5798),
        app_seedterm_foreground: Color::from_argb(0xffe8edf5),
        app_seedterm_cursor: Color::from_argb(0xffe8edf5),
        app_stopwatch_panel: Color::from_argb(0xff1f232a),
        app_stopwatch_running: Color::from_argb(0xff54c8c0),
        app_stopwatch_stopped: Color::from_argb(0xff99a6b9),
        app_stopwatch_pending: Color::from_argb(0xff66a8fd),
        app_stopwatch_pending_deep: Color::from_argb(0xff8ea7c7),
        app_stopwatch_closing: Color::from_argb(0xffe0a44a),
        app_stopwatch_rung: Color::from_argb(0xffff7f71),
        app_stopwatch_dial_track: Color::from_argb(0xff292f3a),
        app_stopwatch_dial_tick: Color::from_argb(0xff3f4854),
        app_stopwatch_dial_tick_strong: Color::from_argb(0xff5c687f),
        app_stopwatch_lap_alternate: Color::from_argb(0xff22262e),
        app_stopwatch_lap_quickest: Color::from_argb(0xff7fd8a0),
        app_stopwatch_lap_slowest: Color::from_argb(0xffe0a44a),
        app_stopwatch_tile_picked: Color::from_argb(0xff363c45),
        app_stopwatch_tile_hovered: Color::from_argb(0xff1e2229),
        app_task_manager_heat_low: Color::from_argb(0xff8fd9a8),
        app_task_manager_heat_middle: Color::from_argb(0xffe6c777),
        app_task_manager_heat_high: Color::from_argb(0xffff9478),
        app_task_manager_field: Color::from_argb(0xff11141a),
        app_task_manager_graph_background: Color::from_argb(0xff081209),
        app_task_manager_graph_grid: Color::from_argb(0xff17371e),
        app_task_manager_graph_fill: GraphColours::BRIGHT.fill,
        app_task_manager_graph_line: GraphColours::BRIGHT.line,
        app_task_manager_network_receive: GraphColours::BRIGHT.receive,
        app_task_manager_network_send: GraphColours::BRIGHT.send,
        app_task_manager_process_legend: Color::from_argb(0xff242933),
        app_task_manager_process_legend_alternate: Color::from_argb(0xff20252e),
        app_task_manager_meter_on: Color::from_argb(0xff3ad46a),
        app_task_manager_meter_off: Color::from_argb(0xff0c1a10),
        app_task_manager_tab_accent: Color::from_argb(0xff7da1da),
        app_task_manager_graph_selected: Color::from_argb(0xffc7f7d2),
        shared_background: Color::from_argb(0xff1b1e24),
        shared_chrome: Color::from_argb(0xff21252e),
        shared_divider: Color::from_argb(0xff2e3440),
        shared_row_hovered: Color::from_argb(0xff262b35),
        shared_row_alternate: Color::from_argb(0xff1e2129),
        shared_tile: Color::from_argb(0xff232833),
        shared_tile_edge: Color::from_argb(0xff2f3644),
        shared_tile_hovered: Color::from_argb(0xff333c4d),
        shared_paper: Color::from_argb(0xff141821),
        shared_page_mark: Color::from_argb(0xff414c60),
        shared_text: Color::from_argb(0xffe8ecf4),
        shared_text_muted: Color::from_argb(0xffa9b3c8),
        shared_text_strong: Color::from_argb(0xfff6f9ff),
        shared_text_error: Color::from_argb(0xffff9b8f),
        shared_text_success: Color::from_argb(0xff8fd9a8),
        shared_link: Color::from_argb(0xff82b4ff),
        shared_quote_bar: Color::from_argb(0xff3a4556),
        shared_button_idle: Color::from_argb(0xff3c414d),
        shared_button_disabled: Color::from_argb(0xff24272f),
        shared_button_edge: Color::from_argb(0xff44506a),
        shared_button_danger: Color::from_argb(0xff8f3b3b),
        shared_button_danger_pressed: Color::from_argb(0xff763232),
        shared_field: Color::from_argb(0xff161920),
        shared_field_edge: Color::from_argb(0xff687283),
        shared_caret: Color::from_argb(0xffdfe7f5),
        shared_scroll_track: Color::from_argb(0xff1e222a),
        shared_scroll_thumb: Color::from_argb(0xff697285),
        shared_bevel_light: Color::from_argb(0xff3f4757),
        shared_bevel_shadow: Color::from_argb(0xff0f1217),
        shared_text_disabled: Color::from_argb(0xff5f6879),
        shared_dialog: Color::from_argb(0xff242933),
        shared_dialog_edge: Color::from_argb(0xff3d4757),
        shared_scrim: Color::from_argb(0xff000000),
        shared_progress_track: Color::from_argb(0xff353c4b),
        shared_locked: Color::from_argb(0xffe0b062),
        shared_unlocked: Color::from_argb(0xff8fd9a8),
        shared_row_selected: Color::from_argb(0xff324569),
        shared_row_focused: Color::from_argb(0xff8fb4ef),
        shared_text_directory: Color::from_argb(0xffbcd2ff),
        shared_button_pressed: Color::from_argb(0xff3c4657),
        shared_button_primary: Color::from_argb(0xff3a5f9e),
        shared_button_primary_pressed: Color::from_argb(0xff2f4f86),
        shared_field_edge_focused: Color::from_argb(0xff8fb4ef),
        shared_field_selection: Color::from_argb(0xff2a4573),
        shared_button_pushed: Color::from_argb(0xff23272f),
        shared_progress: Color::from_argb(0xff6e92ca),
        shared_drop_target: Color::from_argb(0xff093e8e),
        shared_drop_edge: Color::from_argb(0xffa8ccff),
        table_bevelled_ground: Color::from_argb(0xff14_171d),
        table_bevelled_alternate: Color::from_argb(0xff18_1b21),
        table_bevelled_hovered: Color::from_argb(0xff24_2935),
        table_bevelled_heading: Color::from_argb(0xff26_2b35),
        table_bevelled_heading_hovered: Color::from_argb(0xff30_3643),
        table_bevelled_sort: Color::from_argb(0xffa8_bde0),
        table_bevelled_heading_pressed: Color::from_argb(0xff1e_222a),
        table_bevelled_selected: Color::from_argb(0xff26_518f),
        table_bevelled_selected_ink: Color::from_argb(0xffff_ffff),
        tabs_bevelled_tab: Color::from_argb(0xff23_272f),
        tabs_document_ground: Color::from_argb(0xff14_171c),
        tabs_separator: Color::from_argb(0xff39_424f),
        tabs_accent: Color::from_argb(0xff6d_90c8),
        find_bar_match: Color::from_argb(0xff403925),
        find_bar_match_current: Color::from_argb(0xff7b2a00),
        chart_grid: Color::from_argb(0xff1d_222b),
        chart_axis: Color::from_argb(0xff4a_566b),
        chart_label: Color::from_argb(0xff788196),
        chart_guide: Color::from_argb(0xff5c_6880),
        chart_face: Color::from_argb(0xff10_131a),
        chart_bevelled_grid: Color::from_argb(0xff23_2936),
        chart_bevelled_axis: Color::from_argb(0xff3a_4354),
        slider_playhead: Color::from_argb(0xffff_5a4f),
        choice_accent: Color::from_argb(0xff5d8ff0),
        colour_picker_swatch_check_light: Color::from_argb(0xffd0_d0d0),
        colour_picker_swatch_check_dark: Color::from_argb(0xff8a_8a8a),
        app_notepad_view_faint_text: Color::from_argb(0xff778292),
        app_notepad_view_notice: Color::from_argb(0xff2b_3444),
        app_notepad_view_modified: Color::from_argb(0xffd9_a441),
        app_notepad_view_word_match: Color::from_argb(0xff2e3949),
        app_paint_view_well: Color::from_argb(0xff12_141a),
        app_paint_view_ants_light: Color::from_argb(0xffff_ffff),
        app_paint_view_ants_dark: Color::from_argb(0xff10_1216),
        app_paint_view_chosen_color: Color::from_argb(0xff4e_74ad),
        app_paint_pictures_check_light: Color::from_argb(0xff53_5a66),
        app_paint_pictures_check_dark: Color::from_argb(0xff44_4a55),
        picker_dark_mark: Color::from_argb(0xff000000),
        picker_light_mark: Color::from_argb(0xffffffff),
        tray_label: Color::from_argb(0xffffffff),
        calculator_settling_wash: Color::from_argb(0x801c1c1c),
        stopwatch_shade_ground: Color::from_argb(0xff000000),
        tabs_chosen_face: Color::from_argb(0xff2c313c),
        tray_badge: Color::from_argb(0xff2468bd),
        tray_badge_attention: Color::from_argb(0xffb43d25),
    };
}

impl Default for WidgetPalette {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetShape {
    pub app_calculator_key_radius: i32,
    pub app_calculator_radius: i32,
    pub shared_radius: i32,
    pub shared_dialog_radius: i32,
    pub tabs_radius: i32,
    pub slider_handle_radius: i32,
    pub date_picker_radius: i32,
    pub menu_lit_radius: i32,
    pub number_field_radius: i32,
    pub scrollbar_radius: i32,
    pub chart_readout_radius: i32,
    pub colour_picker_swatch_radius: i32,
    pub app_paint_view_corner: i32,
    pub app_paint_view_first_corner: i32,
    pub tray_label_radius: i32,
    pub task_manager_panel_radius: i32,
    /// Corner radius for small indicators, handles, and meter bars (shared_mark_radius), and for
    /// smaller inner control marks like a checkbox square (shared_small_radius).
    pub shared_mark_radius: i32,
    pub shared_small_radius: i32,
}

impl WidgetShape {
    pub const ORIGINAL: Self = Self {
        app_calculator_key_radius: 6,
        app_calculator_radius: 0,
        shared_radius: 4,
        shared_dialog_radius: 8,
        tabs_radius: 6,
        slider_handle_radius: 3,
        date_picker_radius: 0,
        menu_lit_radius: 0,
        number_field_radius: 2,
        scrollbar_radius: 3,
        chart_readout_radius: 0,
        colour_picker_swatch_radius: 0,
        app_paint_view_corner: 5,
        app_paint_view_first_corner: 15,
        tray_label_radius: 7,
        task_manager_panel_radius: 0,
        shared_mark_radius: 3,
        shared_small_radius: 2,
    };
}

impl Default for WidgetShape {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetSpacing {
    pub app_calculator_key_gap: i32,
    pub app_calculator_gap: i32,
    pub app_calculator_padding: i32,
    pub app_calculator_field_height: i32,
    pub app_calculator_answer_height: i32,
    pub app_calculator_note_height: i32,
    pub app_calculator_key_row_height: i32,
    pub app_calculator_keypad_sizes: i32,
    pub app_calculator_keypad_sizes_64: i32,
    pub app_hardware_inspector_padding: i32,
    pub app_hardware_inspector_group_header_height: i32,
    pub app_hardware_inspector_group_spacing: i32,
    pub app_hardware_inspector_category_height: i32,
    pub app_hardware_inspector_sidebar_sizes: i32,
    pub app_hardware_inspector_sidebar_sizes_150: i32,
    pub app_hardware_inspector_sidebar_sizes_300: i32,
    pub app_hardware_inspector_scroll_thumb_inset: i32,
    pub app_hardware_inspector_field_width: i32,
    pub app_hardware_inspector_cell_inset: i32,
    pub app_seedterm_grid_margin: i32,
    pub app_seedterm_default_text_size: i32,
    pub app_seedterm_tab_strip_height: i32,
    pub app_seedterm_tab_maximum_width: i32,
    pub app_seedterm_tab_minimum_width: i32,
    pub app_seedterm_dialog_width: i32,
    pub app_seedterm_scrollbar_width: i32,
    pub app_stopwatch_padding: i32,
    pub app_stopwatch_tab_height: i32,
    pub app_stopwatch_tab_width: i32,
    pub app_stopwatch_chime_width: i32,
    pub app_stopwatch_dial_thickness: i32,
    pub app_stopwatch_dial_margin: i32,
    pub app_stopwatch_note_height: i32,
    pub app_stopwatch_tick_length: i32,
    pub app_stopwatch_tick_length_strong: i32,
    pub app_stopwatch_control_height: i32,
    pub app_stopwatch_control_width: i32,
    pub app_stopwatch_lap_row_height: i32,
    pub app_stopwatch_lap_number_width: i32,
    pub app_stopwatch_lap_number_minimum: i32,
    pub app_stopwatch_lap_time_minimum: i32,
    pub app_stopwatch_field_width: i32,
    pub app_stopwatch_field_label_width: i32,
    pub app_stopwatch_name_label_width: i32,
    pub app_stopwatch_name_field_width: i32,
    pub app_stopwatch_chip_width: i32,
    pub app_stopwatch_tile_margin: i32,
    pub app_stopwatch_tile_ring_inset: i32,
    pub app_stopwatch_ticks_from: i32,
    pub app_stopwatch_remove_width: i32,
    pub app_stopwatch_remove_height: i32,
    pub app_task_manager_process_legend_width: i32,
    pub app_task_manager_process_legend_value_width: i32,
    pub app_task_manager_gap: i32,
    pub app_task_manager_tab_height: i32,
    pub app_task_manager_detail_height: i32,
    pub app_task_manager_button_row_height: i32,
    pub app_task_manager_button_width: i32,
    pub app_task_manager_field_width: i32,
    pub shared_tile_width: i32,
    pub shared_tile_height: i32,
    pub shared_preview_row_art: i32,
    pub shared_tile_art_height: i32,
    pub shared_drag_art: i32,
    pub shared_drag_label_width: i32,
    pub shared_drag_threshold: i32,
    pub shared_scrollbar_width: i32,
    pub shared_gap: i32,
    pub shared_padding: i32,
    pub shared_bevel_depth: i32,
    pub shared_button_height: i32,
    pub shared_small_button_height: i32,
    pub shared_button_padding: i32,
    pub shared_row_height: i32,
    pub shared_sidebar_row_height: i32,
    pub shared_row_mark: i32,
    pub shared_preview_row_height: i32,
    pub shared_sidebar_heading_height: i32,
    pub shared_toolbar_height: i32,
    pub shared_status_height: i32,
    pub shared_status_meter_width: i32,
    pub shared_status_meter_height: i32,
    pub shared_status_mark: i32,
    pub shared_status_least_message: i32,
    pub shared_drop_edge_width: i32,
    pub shared_header_height: i32,
    pub shared_sidebar_sizes: i32,
    pub shared_sidebar_sizes_120: i32,
    pub shared_sidebar_sizes_240: i32,
}

impl WidgetSpacing {
    pub const ORIGINAL: Self = Self {
        app_calculator_key_gap: 5,
        app_calculator_gap: 8,
        app_calculator_padding: 10,
        app_calculator_field_height: 46,
        app_calculator_answer_height: 34,
        app_calculator_note_height: 18,
        app_calculator_key_row_height: 40,
        app_calculator_keypad_sizes: 22,
        app_calculator_keypad_sizes_64: 64,
        app_hardware_inspector_padding: 10,
        app_hardware_inspector_group_header_height: 26,
        app_hardware_inspector_group_spacing: 10,
        app_hardware_inspector_category_height: 40,
        app_hardware_inspector_sidebar_sizes: 232,
        app_hardware_inspector_sidebar_sizes_150: 150,
        app_hardware_inspector_sidebar_sizes_300: 300,
        app_hardware_inspector_scroll_thumb_inset: 2,
        app_hardware_inspector_field_width: 240,
        app_hardware_inspector_cell_inset: 6,
        app_seedterm_grid_margin: 4,
        app_seedterm_default_text_size: 15,
        app_seedterm_tab_strip_height: 30,
        app_seedterm_tab_maximum_width: 190,
        app_seedterm_tab_minimum_width: 64,
        app_seedterm_dialog_width: 460,
        app_seedterm_scrollbar_width: 9,
        app_stopwatch_padding: 12,
        app_stopwatch_tab_height: 40,
        app_stopwatch_tab_width: 128,
        app_stopwatch_chime_width: 104,
        app_stopwatch_dial_thickness: 9,
        app_stopwatch_dial_margin: 16,
        app_stopwatch_note_height: 22,
        app_stopwatch_tick_length: 5,
        app_stopwatch_tick_length_strong: 9,
        app_stopwatch_control_height: 38,
        app_stopwatch_control_width: 124,
        app_stopwatch_lap_row_height: 26,
        app_stopwatch_lap_number_width: 92,
        app_stopwatch_lap_number_minimum: 56,
        app_stopwatch_lap_time_minimum: 72,
        app_stopwatch_field_width: 150,
        app_stopwatch_field_label_width: 44,
        app_stopwatch_name_label_width: 52,
        app_stopwatch_name_field_width: 190,
        app_stopwatch_chip_width: 82,
        app_stopwatch_tile_margin: 8,
        app_stopwatch_tile_ring_inset: 2,
        app_stopwatch_ticks_from: 180,
        app_stopwatch_remove_width: 26,
        app_stopwatch_remove_height: 20,
        app_task_manager_process_legend_width: 300,
        app_task_manager_process_legend_value_width: 84,
        app_task_manager_gap: 6,
        app_task_manager_tab_height: 28,
        app_task_manager_detail_height: 22,
        app_task_manager_button_row_height: 42,
        app_task_manager_button_width: 104,
        app_task_manager_field_width: 200,
        shared_tile_width: 136,
        shared_tile_height: 132,
        shared_preview_row_art: 52,
        shared_tile_art_height: 80,
        shared_drag_art: 32,
        shared_drag_label_width: 200,
        shared_drag_threshold: 6,
        shared_scrollbar_width: 10,
        shared_gap: 8,
        shared_padding: 8,
        shared_bevel_depth: 1,
        shared_button_height: 28,
        shared_small_button_height: 24,
        shared_button_padding: 12,
        shared_row_height: 24,
        shared_sidebar_row_height: 26,
        shared_row_mark: 16,
        shared_preview_row_height: 68,
        shared_sidebar_heading_height: 22,
        shared_toolbar_height: 38,
        shared_status_height: 24,
        shared_status_meter_width: 140,
        shared_status_meter_height: 6,
        shared_status_mark: 12,
        shared_status_least_message: 120,
        shared_drop_edge_width: 2,
        shared_header_height: 24,
        shared_sidebar_sizes: 210,
        shared_sidebar_sizes_120: 120,
        shared_sidebar_sizes_240: 240,
    };
}

impl Default for WidgetSpacing {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetTypography {
    pub app_calculator_typing_text_size: f32,
    pub app_calculator_answer_text_size: f32,
    pub app_calculator_text_size: f32,
    pub app_calculator_small_text_size: f32,
    pub app_calculator_key_text_size: f32,
    pub app_calculator_key_small_text_size: f32,
    pub app_hardware_inspector_small_text_size: f32,
    pub app_hardware_inspector_heading_text_size: f32,
    pub app_hardware_inspector_title_text_size: f32,
    pub app_stopwatch_face_size: f32,
    pub app_stopwatch_face_minimum_size: f32,
    pub app_task_manager_small_text_size: f32,
    pub app_task_manager_heading_text_size: f32,
    pub app_task_manager_readout_text_size: f32,
    pub shared_text_size: f32,
    pub shared_small_text_size: f32,
    pub shared_heading_text_size: f32,
}

impl WidgetTypography {
    pub const ORIGINAL: Self = Self {
        app_calculator_typing_text_size: 22.0,
        app_calculator_answer_text_size: 20.0,
        app_calculator_text_size: 13.0,
        app_calculator_small_text_size: 11.0,
        app_calculator_key_text_size: 17.0,
        app_calculator_key_small_text_size: 13.0,
        app_hardware_inspector_small_text_size: 11.0,
        app_hardware_inspector_heading_text_size: 14.0,
        app_hardware_inspector_title_text_size: 17.0,
        app_stopwatch_face_size: 66.0,
        app_stopwatch_face_minimum_size: 22.0,
        app_task_manager_small_text_size: 11.0,
        app_task_manager_heading_text_size: 14.0,
        app_task_manager_readout_text_size: 30.0,
        shared_text_size: 13.0,
        shared_small_text_size: 11.5,
        shared_heading_text_size: 15.0,
    };
}

impl Default for WidgetTypography {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WidgetElevation {
    pub scrim_opacity: i32,
    pub popover_spread: i32,
    pub popover_drop: i32,
    pub popover_opacity: i32,
    pub menu_shadow_layers: [[i32; 2]; 3],
    /// How far the command palette dims the window behind it, in
    /// thousandths: lighter than a dialog's wash, because the palette is a
    /// strip to type into rather than a question to answer.
    pub command_palette_scrim_opacity: i32,
}

impl WidgetElevation {
    pub const ORIGINAL: Self = Self {
        scrim_opacity: 550,
        popover_spread: 4,
        popover_drop: 2,
        popover_opacity: 90,
        menu_shadow_layers: [[1, 450], [2, 300], [3, 150]],
        command_palette_scrim_opacity: 450,
    };
}

impl Default for WidgetElevation {
    fn default() -> Self {
        Self::ORIGINAL
    }
}

/// Task Manager's graph colours for a theme file that leaves them out.
struct GraphColours {
    fill: Color,
    line: Color,
    receive: Color,
    send: Color,
}

impl GraphColours {
    /// Original's, which read on dark grounds.
    const BRIGHT: Self = Self {
        fill: Color::from_argb(0xff1d7538),
        line: Color::from_argb(0xff46ea7b),
        receive: Color::from_argb(0xff46ea7b),
        send: Color::from_argb(0xff67a2f4),
    };
    /// Deep inks for light grounds. They still reach a mark's contrast on a
    /// near-black graph, which a light window may hold.
    const DEEP: Self = Self {
        fill: Color::from_argb(0xffa3d3b2),
        line: Color::from_argb(0xff0f7540),
        receive: Color::from_argb(0xff0f7540),
        send: Color::from_argb(0xff2b5fb0),
    };
}

/// The roles a theme file may leave out, filled by [`read_palette`].
pub(super) const MAY_BE_LEFT_OUT: [&str; 4] = [
    "app_task_manager_graph_fill",
    "app_task_manager_graph_line",
    "app_task_manager_network_receive",
    "app_task_manager_network_send",
];

/// Marks a role its theme file left out until [`read_palette`] fills it.
const fn left_out() -> Color {
    Color::TRANSPARENT
}

/// Reads a palette and fills the roles its file left out with the colours that
/// read best on that palette's own grounds.
pub(super) fn read_palette<'de, D: Deserializer<'de>>(
    reader: D,
) -> Result<WidgetPalette, D::Error> {
    let mut palette = WidgetPalette::deserialize(reader)?;
    palette.fill_left_out();
    Ok(palette)
}

impl WidgetPalette {
    fn fill_left_out(&mut self) {
        let graph = self.app_task_manager_graph_background;
        let window = self.shared_background;
        // The share of its required contrast an ink reaches where it does worst.
        let share = |ink: Color, grounds: &[(Color, f64)]| {
            grounds
                .iter()
                .map(|(ground, need)| {
                    contrast_ratio(ink.rgb_channels(), ground.rgb_channels()) / need
                })
                .fold(f64::INFINITY, f64::min)
        };
        let best = |pick: fn(&GraphColours) -> Color, grounds: &[(Color, f64)]| {
            let (bright, deep) = (GraphColours::BRIGHT, GraphColours::DEEP);
            if share(pick(&bright), grounds) >= share(pick(&deep), grounds) {
                bright
            } else {
                deep
            }
        };
        let bars = best(|colours| colours.line, &[(graph, MARK)]);
        let network = best(|colours| colours.receive, &[(graph, MARK), (window, TEXT)]);
        for (role, colour) in [
            (&mut self.app_task_manager_graph_fill, bars.fill),
            (&mut self.app_task_manager_graph_line, bars.line),
            (&mut self.app_task_manager_network_receive, network.receive),
            (&mut self.app_task_manager_network_send, network.send),
        ] {
            if *role == left_out() {
                *role = colour;
            }
        }
    }

    pub(super) fn follow(&mut self, accent: &AccentRoles) {
        self.app_calculator_key_pressed =
            accent.recolor(self.app_calculator_key_pressed, Role::PressedControl);
        self.app_calculator_key_operator_pressed = accent.recolor(
            self.app_calculator_key_operator_pressed,
            Role::PressedControl,
        );
        self.app_calculator_key_accent =
            accent.recolor(self.app_calculator_key_accent, Role::Focus);
        self.app_hardware_inspector_text_selected =
            accent.recolor(self.app_hardware_inspector_text_selected, Role::Text);
        self.app_seedterm_tab_active =
            accent.recolor(self.app_seedterm_tab_active, Role::Selection);
        self.app_seedterm_palette = accent.recolor(self.app_seedterm_palette, Role::Selection);
        self.app_task_manager_tab_accent =
            accent.recolor(self.app_task_manager_tab_accent, Role::Focus);
        self.app_task_manager_graph_selected =
            accent.recolor(self.app_task_manager_graph_selected, Role::Focus);
        self.shared_row_selected = accent.recolor(self.shared_row_selected, Role::Selection);
        self.shared_row_focused = accent.recolor(self.shared_row_focused, Role::Focus);
        self.shared_text_directory = accent.recolor(self.shared_text_directory, Role::Accent);
        self.shared_button_pressed =
            accent.recolor(self.shared_button_pressed, Role::PressedControl);
        self.shared_button_primary =
            accent.recolor(self.shared_button_primary, Role::ActiveControl);
        self.shared_button_primary_pressed =
            accent.recolor(self.shared_button_primary_pressed, Role::PressedControl);
        self.shared_field_edge_focused =
            accent.recolor(self.shared_field_edge_focused, Role::Focus);
        self.shared_field_selection = accent.recolor(self.shared_field_selection, Role::Selection);
        self.shared_button_pushed = accent.recolor(self.shared_button_pushed, Role::PressedControl);
        self.shared_progress = accent.recolor(self.shared_progress, Role::Accent);
        self.shared_drop_target = accent.recolor(self.shared_drop_target, Role::ActiveControl);
        self.shared_drop_edge = accent.recolor(self.shared_drop_edge, Role::Accent);
        self.table_bevelled_heading_pressed =
            accent.recolor(self.table_bevelled_heading_pressed, Role::PressedControl);
        self.table_bevelled_selected =
            accent.recolor(self.table_bevelled_selected, Role::Selection);
        self.table_bevelled_selected_ink =
            accent.recolor(self.table_bevelled_selected_ink, Role::Text);
        self.tabs_accent = accent.recolor(self.tabs_accent, Role::Accent);
        self.choice_accent = accent.recolor(self.choice_accent, Role::Accent);
        self.app_paint_view_chosen_color =
            accent.recolor(self.app_paint_view_chosen_color, Role::Focus);
        self.tabs_chosen_face = accent.recolor(self.tabs_chosen_face, Role::Selection);
    }
}

const TABLE_HEADINGS: &[&str] = &[
    "widgets.table_bevelled_heading",
    "widgets.table_bevelled_heading_hovered",
    "widgets.table_bevelled_heading_pressed",
];

const TABLE_ROWS: &[&str] = &[
    "widgets.table_bevelled_ground",
    "widgets.table_bevelled_alternate",
    "widgets.table_bevelled_hovered",
];

const STOPWATCH_TILES: &[&str] = &[
    "widgets.shared_background",
    "widgets.app_stopwatch_tile_picked",
    "widgets.app_stopwatch_tile_hovered",
];

const HEAT_LEVELS: &[&str] = &[
    "widgets.app_task_manager_heat_low",
    "widgets.app_task_manager_heat_middle",
    "widgets.app_task_manager_heat_high",
];

/// The pairs of this family's colours drawn one on the other, which every
/// shipped theme has to keep readable ([`super::readability`]).
pub(super) const PAIRS: &[Pair] = &[
    Pair::mark("widgets.shared_text", "widgets.shared_progress_track"),
    Pair::selection("widgets.shared_button_idle", "widgets.shared_chrome"),
    Pair::mark("widgets.shared_text_muted", "widgets.shared_button_idle"),
    Pair::selection("widgets.shared_row_selected", "widgets.shared_dialog"),
    Pair::mark("widgets.slider_playhead", "widgets.shared_chrome"),
    Pair::mark("widgets.picker_light_mark", "widgets.picker_dark_mark"),
    // Forms built of the shared controls (the Control UI's window).
    Pair::inactive("widgets.shared_text_muted", "forms.window_background"),
    // Tab strips: standard, bevelled and document.
    // The chosen tab stands a step out of the strip and is underlined in
    // the accent, which marks it where its face cannot stand apart.
    Pair::selection("widgets.tabs_chosen_face", "widgets.shared_chrome")
        .cued("widgets.tabs_accent"),
    // A document's chosen tab carries an edge in the focus colour along its
    // top, which marks it where its face cannot stand apart.
    Pair::selection("widgets.shared_chrome", "widgets.tabs_document_ground")
        .cued("widgets.shared_field_edge_focused"),
    Pair::selection(
        "widgets.shared_drop_target",
        "widgets.table_bevelled_ground",
    ),
    Pair::text("widgets.shared_text", "widgets.table_bevelled_selected"),
    Pair::mark("widgets.chart_guide", "widgets.chart_face"),
    Pair::inactive(
        "widgets.app_calculator_text_faint",
        "widgets.calculator_settling_wash",
    )
    .over("widgets.app_calculator_plot_background"),
    Pair::text("widgets.shared_text", "widgets.app_calculator_key_pressed"),
    Pair::text("widgets.shared_text", "widgets.app_calculator_readout"),
    Pair::text("widgets.shared_text_error", "widgets.shared_row_hovered"),
    Pair::text(
        "widgets.shared_text",
        "widgets.app_hardware_inspector_bar_track",
    ),
    Pair::text(
        "widgets.app_hardware_inspector_text_selected",
        "widgets.shared_row_selected",
    ),
    Pair::selection(
        "widgets.shared_row_selected",
        "widgets.app_hardware_inspector_panel",
    ),
    Pair::selection("widgets.app_seedterm_tab_active", "widgets.shared_chrome")
        .cued("widgets.shared_field_edge_focused"),
    Pair::text("widgets.shared_text", "widgets.app_seedterm_tab_active"),
    Pair::mark(
        "widgets.shared_text_muted",
        "widgets.app_seedterm_tab_active",
    ),
    Pair::mark(
        "widgets.shared_text_success",
        "widgets.shared_button_pressed",
    ),
    Pair::selection(
        "widgets.app_stopwatch_tile_picked",
        "widgets.shared_background",
    ),
    Pair::mark("widgets.shared_text", "widgets.app_stopwatch_dial_track"),
    Pair::mark("widgets.app_stopwatch_rung", "widgets.tabs_chosen_face"),
    Pair::text(
        "widgets.shared_text_strong",
        "widgets.app_task_manager_process_legend",
    ),
    Pair::text("widgets.shared_text", "widgets.app_task_manager_field"),
    Pair::text(
        "widgets.shared_text_muted",
        "widgets.app_task_manager_field",
    ),
    Pair::mark(
        "widgets.app_task_manager_meter_on",
        "widgets.app_task_manager_meter_off",
    ),
    Pair::mark(
        "widgets.app_task_manager_graph_selected",
        "widgets.app_task_manager_graph_background",
    ),
    Pair::text("widgets.shared_text", "widgets.app_notepad_view_notice"),
    Pair::text("widgets.shared_text", "widgets.app_notepad_view_word_match"),
    // A failure written on a chosen list row (see the locked-amber warning group below).
    Pair::text("widgets.shared_text_error", "widgets.shared_row_selected"),
];

pub(super) const PAIR_GROUPS: &[PairGroup] = &[
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_directory",
            "widgets.shared_text_muted",
        ],
        &[
            "widgets.shared_background",
            "widgets.shared_row_alternate",
            "widgets.shared_row_hovered",
            "widgets.shared_row_selected",
            "widgets.shared_drop_target",
            "widgets.shared_tile",
            "widgets.shared_tile_hovered",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_row_focused"],
        &[
            "widgets.shared_background",
            "widgets.shared_row_alternate",
            "widgets.shared_row_hovered",
            "widgets.shared_row_selected",
            "widgets.shared_tile",
            "widgets.shared_tile_hovered",
            "widgets.shared_chrome",
            "widgets.shared_dialog",
            "widgets.shared_button_primary",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_drop_edge"],
        &[
            "widgets.shared_drop_target",
            "widgets.shared_background",
            "widgets.shared_chrome",
        ],
    ),
    PairGroup::selection(
        &["widgets.shared_row_selected", "widgets.shared_drop_target"],
        &[
            "widgets.shared_background",
            "widgets.shared_row_alternate",
            "widgets.shared_chrome",
        ],
    ),
    // A file's page in a list, a tile or a preview, charts on paper, and File
    // Explorer's Git badges, each a disc ringed and marked in the page's
    // colour: changed (locked), staged (link), new (success), conflict (error).
    PairGroup::text(
        &[
            "widgets.shared_text_muted",
            "widgets.chart_label",
            "widgets.shared_text_strong",
        ],
        &["widgets.shared_paper"],
    ),
    PairGroup::mark(
        &[
            "widgets.shared_locked",
            "widgets.shared_link",
            "widgets.shared_text_success",
            "widgets.shared_text_error",
        ],
        &["widgets.shared_paper"],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_strong",
            "widgets.shared_text_muted",
            "widgets.shared_text_directory",
            "widgets.shared_text_success",
            "widgets.shared_text_error",
            "widgets.shared_link",
        ],
        &["widgets.shared_chrome"],
    ),
    PairGroup::inactive(
        &["widgets.shared_text_disabled"],
        &[
            "widgets.shared_chrome",
            "widgets.shared_row_selected",
            "widgets.shared_row_hovered",
            "widgets.shared_dialog",
            "widgets.tabs_document_ground",
            "widgets.shared_paper",
            "widgets.chart_face",
            "widgets.app_hardware_inspector_panel",
            "widgets.app_hardware_inspector_group",
            "widgets.shared_row_alternate",
            "widgets.shared_background",
            "widgets.app_seedterm_tab_active",
            "widgets.app_task_manager_process_legend",
            "widgets.app_task_manager_process_legend_alternate",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_locked", "widgets.shared_unlocked"],
        &[
            "widgets.shared_chrome",
            "widgets.shared_row_selected",
            "widgets.shared_row_hovered",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_field_edge_focused"],
        &[
            "widgets.shared_row_selected",
            "widgets.shared_chrome",
            "widgets.shared_field",
            "widgets.shared_dialog",
            "widgets.shared_background",
            "widgets.shared_button_primary",
            "forms.window_background",
            "widgets.tabs_chosen_face",
            "widgets.tabs_bevelled_tab",
            "widgets.shared_button_pushed",
            "widgets.tabs_document_ground",
            "widgets.app_seedterm_tab_active",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_progress"],
        &[
            "widgets.shared_chrome",
            "widgets.shared_progress_track",
            "widgets.shared_field",
            "widgets.shared_dialog",
            "widgets.shared_row_selected",
        ],
    ),
    PairGroup::mark(
        &[
            "widgets.shared_text_error",
            "widgets.shared_locked",
            "widgets.shared_unlocked",
        ],
        &[
            "widgets.shared_progress_track",
            "widgets.shared_scroll_track",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_scroll_thumb"],
        &["widgets.shared_scroll_track", "widgets.shared_dialog"],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_strong",
            "widgets.shared_text_muted",
            "widgets.shared_text_error",
            "widgets.shared_text_success",
        ],
        &["widgets.shared_field"],
    ),
    PairGroup::selection(
        &["widgets.shared_field_selection"],
        &[
            "widgets.shared_field",
            "widgets.shared_chrome",
            "widgets.shared_dialog",
        ],
    ),
    PairGroup::selection(
        &[
            "widgets.find_bar_match",
            "widgets.app_notepad_view_word_match",
        ],
        &["widgets.shared_field"],
    ),
    PairGroup::text(
        &["widgets.shared_text", "widgets.shared_text_muted"],
        &["widgets.shared_field_selection"],
    ),
    PairGroup::mark(
        &["widgets.shared_caret"],
        &[
            "widgets.shared_field",
            "widgets.shared_field_selection",
            "widgets.shared_chrome",
            "widgets.shared_dialog",
            "widgets.app_task_manager_field",
        ],
    ),
    // Field/checkbox resting edge must pass mark contrast because its face barely differs from its
    // surface; button edges are omitted since their labels locate them.
    PairGroup::mark(
        &["widgets.shared_field_edge"],
        &[
            "widgets.shared_background",
            "widgets.shared_dialog",
            "widgets.shared_chrome",
        ],
    ),
    PairGroup::mark(
        &["widgets.shared_text_disabled", "widgets.choice_accent"],
        &["widgets.shared_field"],
    ),
    PairGroup::inactive(
        &[
            "widgets.shared_text",
            "widgets.shared_text_muted",
            "widgets.shared_text_disabled",
            "widgets.shared_text_strong",
        ],
        &["widgets.shared_button_disabled"],
    ),
    PairGroup::text(
        &["widgets.shared_text_strong", "widgets.shared_text"],
        &[
            "widgets.shared_button_idle",
            "widgets.shared_button_pressed",
            "widgets.shared_button_primary",
            "widgets.shared_button_primary_pressed",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text_strong"],
        &[
            "widgets.shared_row_selected",
            "widgets.shared_button_danger",
            "widgets.shared_button_danger_pressed",
            "widgets.shared_button_pushed",
            "forms.window_background",
            "widgets.tabs_chosen_face",
        ],
    ),
    // The default button's face sets it apart from the other buttons, chrome
    // and dialog; its label says where it is.
    PairGroup::selection(
        &["widgets.shared_button_primary"],
        &[
            "widgets.shared_chrome",
            "widgets.shared_button_idle",
            "widgets.shared_dialog",
        ],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_strong",
            "widgets.shared_text_muted",
            "widgets.shared_text_error",
        ],
        &["widgets.shared_dialog"],
    ),
    PairGroup::text(
        &["widgets.shared_text_success"],
        &["widgets.shared_row_selected", "widgets.shared_row_hovered"],
    ),
    PairGroup::mark(
        &["widgets.tabs_accent"],
        &[
            "widgets.shared_chrome",
            "widgets.tabs_chosen_face",
            "widgets.tabs_document_ground",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text_muted"],
        &[
            "widgets.shared_button_pressed",
            "widgets.tabs_bevelled_tab",
            "widgets.shared_button_pushed",
        ],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_muted",
            "widgets.shared_text_success",
            "widgets.shared_text_error",
            "widgets.shared_link",
        ],
        &["widgets.tabs_document_ground"],
    ),
    PairGroup::text(
        &["widgets.shared_text_muted", "widgets.shared_text_strong"],
        TABLE_HEADINGS,
    ),
    PairGroup::inactive(&["widgets.shared_text_disabled"], TABLE_HEADINGS),
    PairGroup::mark(&["widgets.table_bevelled_sort"], TABLE_HEADINGS),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_strong",
            "widgets.shared_text_muted",
        ],
        TABLE_ROWS,
    ),
    PairGroup::text(
        &["widgets.shared_text_error"],
        &[
            "widgets.table_bevelled_ground",
            "widgets.table_bevelled_alternate",
        ],
    ),
    PairGroup::inactive(&["widgets.shared_text_disabled"], TABLE_ROWS),
    PairGroup::text(
        &["widgets.table_bevelled_selected_ink"],
        &[
            "widgets.table_bevelled_selected",
            "widgets.shared_drop_target",
        ],
    ),
    PairGroup::selection(
        &["widgets.table_bevelled_selected"],
        &[
            "widgets.table_bevelled_ground",
            "widgets.table_bevelled_alternate",
            "widgets.app_task_manager_process_legend",
            "widgets.app_task_manager_field",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text_muted", "widgets.shared_text_strong"],
        &["widgets.chart_face"],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_strong",
            "widgets.shared_text_muted",
            "widgets.shared_link",
        ],
        &["widgets.find_bar_match", "widgets.find_bar_match_current"],
    ),
    PairGroup::text(
        &["widgets.tray_label"],
        &[
            "widgets.app_stopwatch_tray_ringing",
            "widgets.app_stopwatch_tray_running",
            "widgets.app_file_explorer_tray_busy",
            "widgets.tray_badge",
            "widgets.tray_badge_attention",
        ],
    ),
    PairGroup::text(
        &[
            "widgets.app_calculator_answer",
            "widgets.app_calculator_text_faint",
        ],
        &["widgets.shared_background", "widgets.app_calculator_panel"],
    ),
    PairGroup::text(
        &["widgets.shared_text_error"],
        &[
            "widgets.shared_background",
            "widgets.shared_button_idle",
            "widgets.app_calculator_key_pressed",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text_muted"],
        &[
            "widgets.app_calculator_panel",
            "widgets.app_calculator_history_line",
            "widgets.app_calculator_history_hovered",
        ],
    ),
    PairGroup::text(
        &["widgets.app_calculator_answer"],
        &[
            "widgets.app_calculator_history_line",
            "widgets.app_calculator_history_hovered",
        ],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.app_calculator_key_name_text",
        ],
        &[
            "widgets.app_calculator_key_operator",
            "widgets.app_calculator_key_operator_pressed",
        ],
    ),
    PairGroup::text(
        &["widgets.app_calculator_text_faint"],
        &[
            "widgets.app_calculator_plot_background",
            "widgets.app_calculator_readout",
        ],
    ),
    PairGroup::mark(
        &["widgets.app_calculator_key_accent"],
        &[
            "widgets.app_calculator_key_operator",
            "widgets.shared_background",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text", "widgets.shared_text_muted"],
        &[
            "widgets.app_hardware_inspector_panel",
            "widgets.app_hardware_inspector_group",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text_strong", "widgets.shared_text_muted"],
        &["widgets.app_hardware_inspector_group_header"],
    ),
    PairGroup::text(
        &["widgets.shared_text_success", "widgets.shared_text_error"],
        &[
            "widgets.app_hardware_inspector_group",
            "widgets.shared_row_alternate",
            "widgets.app_hardware_inspector_bar_track",
        ],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text_strong",
            "widgets.app_stopwatch_stopped",
            "widgets.app_stopwatch_pending",
            "widgets.app_stopwatch_pending_deep",
            "widgets.app_stopwatch_closing",
            "widgets.app_stopwatch_rung",
        ],
        STOPWATCH_TILES,
    ),
    PairGroup::mark(&["widgets.tabs_accent"], STOPWATCH_TILES),
    PairGroup::text(
        &["widgets.shared_text_muted"],
        &[
            "widgets.app_stopwatch_tile_picked",
            "widgets.app_stopwatch_tile_hovered",
        ],
    ),
    PairGroup::mark(
        &[
            "widgets.app_stopwatch_running",
            "widgets.app_stopwatch_stopped",
            "widgets.app_stopwatch_pending",
            "widgets.app_stopwatch_pending_deep",
            "widgets.app_stopwatch_closing",
        ],
        &[
            "widgets.app_stopwatch_dial_track",
            "widgets.tabs_chosen_face",
        ],
    ),
    PairGroup::text(
        &[
            "widgets.shared_text",
            "widgets.shared_text_muted",
            "widgets.app_stopwatch_lap_quickest",
            "widgets.app_stopwatch_lap_slowest",
        ],
        &[
            "widgets.app_stopwatch_panel",
            "widgets.app_stopwatch_lap_alternate",
        ],
    ),
    PairGroup::display(HEAT_LEVELS, &["widgets.shared_background"]),
    PairGroup::text(
        HEAT_LEVELS,
        &[
            "widgets.table_bevelled_ground",
            "widgets.table_bevelled_alternate",
            "widgets.table_bevelled_hovered",
            "widgets.app_task_manager_process_legend",
            "widgets.app_task_manager_process_legend_alternate",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text", "widgets.shared_text_muted"],
        &[
            "widgets.app_task_manager_process_legend",
            "widgets.app_task_manager_process_legend_alternate",
        ],
    ),
    PairGroup::text(
        &["widgets.shared_text_muted"],
        &[
            "widgets.app_task_manager_meter_off",
            "widgets.app_task_manager_graph_background",
        ],
    ),
    PairGroup::mark(
        &[
            "widgets.app_task_manager_graph_line",
            "widgets.app_task_manager_network_receive",
            "widgets.app_task_manager_network_send",
        ],
        &["widgets.app_task_manager_graph_background"],
    ),
    // The small received and sent readings beside the network graph.
    PairGroup::text(
        &[
            "widgets.app_task_manager_network_receive",
            "widgets.app_task_manager_network_send",
        ],
        &["widgets.shared_background"],
    ),
    // A process's "dedicated cores" note.
    PairGroup::text(&["widgets.app_task_manager_tab_accent"], TABLE_ROWS),
    PairGroup::mark(
        &["widgets.app_task_manager_tab_accent"],
        &[
            "widgets.app_task_manager_process_legend",
            "widgets.table_bevelled_selected",
        ],
    ),
    PairGroup::mark(
        &["widgets.app_notepad_view_modified"],
        &["widgets.shared_chrome", "widgets.tabs_document_ground"],
    ),
    PairGroup::text(
        &["widgets.app_notepad_view_faint_text"],
        &["widgets.tabs_document_ground", "widgets.shared_field"],
    ),
    PairGroup::mark(
        &["widgets.app_paint_view_chosen_color"],
        &["widgets.app_paint_view_well", "widgets.shared_chrome"],
    ),
    PairGroup::mark(
        &["widgets.app_paint_view_ants_light"],
        &[
            "widgets.app_paint_view_well",
            "widgets.app_paint_view_ants_dark",
        ],
    ),
    // widgets.shared_locked doubles as this family's warning text color (flagged messages, counts,
    // scores), so it must be readable on all list/panel backgrounds including selected rows.
    PairGroup::text(
        &["widgets.shared_locked"],
        &[
            "widgets.shared_background",
            "widgets.shared_chrome",
            "widgets.shared_dialog",
            "widgets.shared_row_hovered",
            "widgets.shared_row_selected",
            "widgets.shared_tile_hovered",
        ],
    ),
];

/// This family's status colours, which every shipped theme keeps apart from
/// each other and from the accent.
pub(super) const STATUS: &[Status] = &[
    // The shared controls: a failure, a success, and the step before a
    // failure (a disk that is nearly full, painted in the locked amber).
    Status {
        warning: Some("widgets.shared_locked"),
        error: Some("widgets.shared_text_error"),
        success: Some("widgets.shared_text_success"),
        accent: "widgets.shared_progress",
    },
    // Stopwatch: a countdown in its last minute, and one that has rung,
    // against a countdown that is simply running.
    Status {
        warning: Some("widgets.app_stopwatch_closing"),
        error: Some("widgets.app_stopwatch_rung"),
        success: None,
        accent: "widgets.app_stopwatch_pending",
    },
];

/// Colours told apart by nothing else: the Stopwatch's quickest and slowest
/// lap, and the two lines sharing Task Manager's network graph.
pub(super) const DISTINCT: &[Distinct] = &[
    Distinct {
        meaning: "the Stopwatch's quickest and slowest lap",
        roles: &[
            "widgets.app_stopwatch_lap_quickest",
            "widgets.app_stopwatch_lap_slowest",
        ],
    },
    Distinct {
        meaning: "Task Manager's received and sent network traffic",
        roles: &[
            "widgets.app_task_manager_network_receive",
            "widgets.app_task_manager_network_send",
        ],
    },
];
