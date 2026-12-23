//! The one place this window's colours and measurements are written down.
//!
//! The shape of this window is Windows' own task manager: a tab strip over a
//! sunken list with pressable column headings, a row of raised buttons under
//! it, a status bar along the bottom, and a Performance tab of segmented
//! meters and history graphs. The *colours* are the chosen theme's, the graphs'
//! included: Original draws them the classic green on near-black, and a light
//! theme draws deep inks on its own pale ground, where that green would vanish.
//!
//! Everything here is `u32` in the `ARGB8888` order `wl_shm` was asked for, and
//! every measurement is in surface-local logical pixels.
//!
//! What this window shares with every other repository window is taken from
//! `seeddesk-app-widgets` rather than written down again: the background, the
//! chrome, the text, the question's wash, and the bevelled look itself — its
//! two tones, its depth, and the button and scrollbar drawn in it
//! ([`seeddesk_app_widgets::controls::ButtonStyle::bevelled`] and
//! [`seeddesk_app_widgets::scrollbar::Scrollbar::paint_raised`]), and the
//! field box sunk into the toolbar. What is written here is this window's own.

use seeddesk_app_widgets::chart::readout::ReadoutStyle;
use seeddesk_app_widgets::chart::ChartStyle;
use seeddesk_app_widgets::controls::FieldStyle;
pub use seeddesk_app_widgets::table::{
    bevelled_selected as row_selected, bevelled_selected_ink as text_selected,
    role_bevelled_hovered as role_row_hovered,
};
pub use seeddesk_app_widgets::theme::{
    bevel, bevel_depth, button_height, field_edge_focused, field_height, header_height,
    role_background, role_chrome, role_divider, role_padding, role_text, role_text_disabled,
    role_text_error, role_text_muted, role_text_strong, row_height, status_height, text_size,
    toolbar_height,
};
use seeddesk_ui::appearance::{
    self,
    theme::{
        self,
        widgets::{WidgetPalette, WidgetSpacing, WidgetTypography},
        Color,
    },
};

fn palette(pick: impl FnOnce(&WidgetPalette) -> Color) -> u32 {
    theme::with(|t| pick(&t.palette.widgets).argb())
}

fn spacing(pick: impl FnOnce(&WidgetSpacing) -> i32) -> i32 {
    theme::with(|t| pick(&t.spacing.widgets))
}

fn scaled_spacing(pick: impl FnOnce(&WidgetSpacing) -> i32) -> i32 {
    appearance::metric(spacing(pick))
}

fn text_pixels(pick: impl FnOnce(&WidgetTypography) -> f32) -> f32 {
    appearance::text_pixels(theme::with(|t| pick(&t.typography.widgets)))
}

#[cfg(test)]
const HEAT_LOW: u32 = WidgetPalette::ORIGINAL.app_task_manager_heat_low.argb();
#[cfg(test)]
const HEAT_MIDDLE: u32 = WidgetPalette::ORIGINAL.app_task_manager_heat_middle.argb();
#[cfg(test)]
const HEAT_HIGH: u32 = WidgetPalette::ORIGINAL.app_task_manager_heat_high.argb();

/// Mark colour for chosen list items (selected disk, process priority), matching the shared tab
/// strip accent.
pub fn tab_accent() -> u32 {
    palette(|p| p.app_task_manager_tab_accent)
}

pub fn field_style() -> FieldStyle {
    FieldStyle {
        face: role_field(),
        selection: row_selected(),
        sunken: Some(bevel()),
        ..FieldStyle::standard()
    }
}

pub fn graph_selected() -> u32 {
    palette(|p| p.app_task_manager_graph_selected)
}
/// How far apart the grid's lines are, both ways: one line every twelve
/// readings across, and every twelve pixels up from the floor.
pub const GRAPH_CELL: i32 = 12;

pub fn graph_style() -> ChartStyle {
    ChartStyle {
        face: role_graph_background(),
        grid: role_graph_grid(),
        guide: graph_selected(),
        empty: role_text_muted(),
        ..ChartStyle::bevelled()
    }
}

pub fn process_legend_style() -> ReadoutStyle {
    ReadoutStyle {
        face: role_process_legend(),
        divider: Some(role_divider()),
        stripe: Some(role_process_legend_alternate()),
        width: Some(scaled_spacing(|s| s.app_task_manager_process_legend_width)),
        value_width: Some(scaled_spacing(|s| {
            s.app_task_manager_process_legend_value_width
        })),
        ..ReadoutStyle::bevelled()
    }
}

pub fn small_text_size() -> f32 {
    text_pixels(|t| t.app_task_manager_small_text_size)
}
pub fn heading_text_size() -> f32 {
    text_pixels(|t| t.app_task_manager_heading_text_size)
}
pub fn readout_text_size() -> f32 {
    text_pixels(|t| t.app_task_manager_readout_text_size)
}

/// Tab strip height; toolbar, row, header, and status heights use the shared helpers
/// (`toolbar_height`, `row_height`, `header_height`, `status_height`).
pub fn tab_height() -> i32 {
    scaled_spacing(|s| s.app_task_manager_tab_height)
}
pub fn detail_height() -> i32 {
    scaled_spacing(|s| s.app_task_manager_detail_height)
}
/// Button row height and button width; button height uses the shared `button_height`.
pub fn button_row_height() -> i32 {
    scaled_spacing(|s| s.app_task_manager_button_row_height)
}
pub fn button_width() -> i32 {
    scaled_spacing(|s| s.app_task_manager_button_width)
}
/// The width of one action button: the common one, and more where the whole
/// label needs it.
pub fn labelled_button_width(text: &seeddesk_app_drawing::text::Text, label: &str) -> i32 {
    button_width().max(seeddesk_app_widgets::theme::button_width(text, label))
}
/// Filter field width in the toolbar; its height uses the shared `field_height`.
pub fn field_width() -> i32 {
    scaled_spacing(|s| s.app_task_manager_field_width)
}

pub const CELL_PADDING: i32 = 6;

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 1000;
pub const INITIAL_HEIGHT: i32 = 870;
/// Below this the table's columns and the Performance tab's panels stop being
/// able to share the window, so it asks never to be given less.
pub const MINIMUM_WIDTH: u32 = 560;
pub const MINIMUM_HEIGHT: u32 = 380;

fn heat_at(fraction: f64, middle: f64, high: f64) -> u32 {
    if fraction >= high {
        role_heat_high()
    } else if fraction >= middle {
        palette(|p| p.app_task_manager_heat_middle)
    } else {
        palette(|p| p.app_task_manager_heat_low)
    }
}

pub fn heat(fraction: f64) -> u32 {
    heat_at(fraction, 0.5, 0.85)
}

/// Disk I/O pressure heat colour; thresholds (0.05, 0.20) are much lower than CPU load because 5%
/// full-stall time is already felt and 20% means tasks stalled a fifth of the time.
pub fn pressure_heat(fraction: f64) -> u32 {
    heat_at(fraction, 0.05, 0.20)
}

pub fn role_heat_high() -> u32 {
    palette(|p| p.app_task_manager_heat_high)
}
pub fn role_field() -> u32 {
    palette(|p| p.app_task_manager_field)
}
pub fn role_graph_background() -> u32 {
    palette(|p| p.app_task_manager_graph_background)
}
pub fn role_graph_grid() -> u32 {
    palette(|p| p.app_task_manager_graph_grid)
}
pub fn role_graph_fill() -> u32 {
    palette(|p| p.app_task_manager_graph_fill)
}
pub fn role_graph_line() -> u32 {
    palette(|p| p.app_task_manager_graph_line)
}
/// Receive and send are two lines on one network graph, and the readings beside
/// it: every shipped theme keeps the two apart, so an overlap still reads as two
/// directions rather than one thicker line.
pub fn role_network_receive() -> u32 {
    palette(|p| p.app_task_manager_network_receive)
}
pub fn role_network_send() -> u32 {
    palette(|p| p.app_task_manager_network_send)
}
pub fn role_process_legend() -> u32 {
    palette(|p| p.app_task_manager_process_legend)
}
pub fn role_process_legend_alternate() -> u32 {
    palette(|p| p.app_task_manager_process_legend_alternate)
}
pub fn role_meter_on() -> u32 {
    palette(|p| p.app_task_manager_meter_on)
}
pub fn role_meter_off() -> u32 {
    palette(|p| p.app_task_manager_meter_off)
}
pub fn role_gap() -> i32 {
    spacing(|s| s.app_task_manager_gap)
}

#[cfg(test)]
mod tests {
    use super::{heat, pressure_heat, HEAT_HIGH, HEAT_LOW, HEAT_MIDDLE};

    #[test]
    fn waiting_on_disks_warms_up_long_before_a_load_would() {
        assert_eq!(pressure_heat(0.0), HEAT_LOW);
        assert_eq!(pressure_heat(0.049), HEAT_LOW);
        assert_eq!(pressure_heat(0.05), HEAT_MIDDLE);
        assert_eq!(pressure_heat(0.33), HEAT_HIGH);
        assert_eq!(heat(0.33), HEAT_LOW, "the same share of a load is quiet");
        assert_eq!(pressure_heat(f64::NAN), HEAT_LOW);
    }

    #[test]
    fn a_measurement_warms_up_as_it_climbs() {
        assert_eq!(heat(0.0), HEAT_LOW);
        assert_eq!(heat(0.49), HEAT_LOW);
        assert_eq!(heat(0.5), HEAT_MIDDLE);
        assert_eq!(heat(0.84), HEAT_MIDDLE);
        assert_eq!(heat(0.85), HEAT_HIGH);
        assert_eq!(heat(2.0), HEAT_HIGH, "and stays there past full");
        assert_eq!(heat(f64::NAN), HEAT_LOW, "an answerless figure stays quiet");
    }
}
