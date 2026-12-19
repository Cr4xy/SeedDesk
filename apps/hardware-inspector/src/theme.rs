//! Window theme tokens; shared colors and metrics defer to seeddesk-app-widgets. Colors are u32
//! ARGB8888 (matching wl_shm) and measurements are surface-local logical pixels.

use crate::canvas::mix;
/// A reading nobody has is still read, so it is quiet rather than disabled.
pub use seeddesk_app_widgets::theme::role_text_muted as role_text_absent;
pub use seeddesk_app_widgets::theme::{
    bevel, bevel_depth, button_height, field_height, role_background, role_chrome, role_divider,
    role_gap, role_row_alternate, role_row_hovered, role_scrollbar_width, role_text,
    role_text_error, role_text_muted, role_text_strong, role_text_success, row_height,
    row_selected, text_size, toolbar_height,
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

pub fn text_selected() -> u32 {
    palette(|p| p.app_hardware_inspector_text_selected)
}

#[cfg(test)]
const BAR_TRACK: u32 = WidgetPalette::ORIGINAL
    .app_hardware_inspector_bar_track
    .argb();
#[cfg(test)]
const BAR_LOW: u32 = WidgetPalette::ORIGINAL
    .app_hardware_inspector_bar_low
    .argb();
#[cfg(test)]
const BAR_MIDDLE: u32 = WidgetPalette::ORIGINAL
    .app_hardware_inspector_bar_middle
    .argb();
#[cfg(test)]
const BAR_HIGH: u32 = WidgetPalette::ORIGINAL
    .app_hardware_inspector_bar_high
    .argb();

pub fn small_text_size() -> f32 {
    text_pixels(|t| t.app_hardware_inspector_small_text_size)
}
pub fn heading_text_size() -> f32 {
    text_pixels(|t| t.app_hardware_inspector_heading_text_size)
}
pub fn title_text_size() -> f32 {
    text_pixels(|t| t.app_hardware_inspector_title_text_size)
}

pub fn group_header_height() -> i32 {
    scaled_spacing(|s| s.app_hardware_inspector_group_header_height)
}
pub fn group_spacing() -> i32 {
    scaled_spacing(|s| s.app_hardware_inspector_group_spacing)
}
pub fn category_height() -> i32 {
    scaled_spacing(|s| s.app_hardware_inspector_category_height)
}
pub fn sidebar_sizes() -> seeddesk_app_widgets::split_pane::Sizes {
    seeddesk_app_widgets::split_pane::Sizes::new(
        scaled_spacing(|s| s.app_hardware_inspector_sidebar_sizes),
        scaled_spacing(|s| s.app_hardware_inspector_sidebar_sizes_150),
        scaled_spacing(|s| s.app_hardware_inspector_sidebar_sizes_300),
    )
}
pub fn scroll_thumb_inset() -> i32 {
    scaled_spacing(|s| s.app_hardware_inspector_scroll_thumb_inset)
}
pub fn field_width() -> i32 {
    scaled_spacing(|s| s.app_hardware_inspector_field_width)
}

pub const LABEL_SHARE: f64 = 0.34;
pub const LABEL_MINIMUM: i32 = 110;
pub const LABEL_MAXIMUM: i32 = 260;

pub fn cell_inset() -> i32 {
    scaled_spacing(|s| s.app_hardware_inspector_cell_inset)
}

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 1040;
pub const INITIAL_HEIGHT: i32 = 700;
/// Below this the sidebar and a reading's two halves stop being able to share
/// the window, so it asks never to be given less.
pub const MINIMUM_WIDTH: u32 = 600;
pub const MINIMUM_HEIGHT: u32 = 380;

pub fn bar(fraction: f64) -> u32 {
    if fraction >= 0.9 {
        palette(|p| p.app_hardware_inspector_bar_high)
    } else if fraction >= 0.7 {
        palette(|p| p.app_hardware_inspector_bar_middle)
    } else {
        palette(|p| p.app_hardware_inspector_bar_low)
    }
}

/// Mixes the bar color over role_bar_track() at 0.42 alpha so value text drawn on top of the bar
/// remains legible.
pub fn bar_fill(fraction: f64) -> u32 {
    mix(role_bar_track(), bar(fraction), 0.42)
}

pub fn role_panel() -> u32 {
    palette(|p| p.app_hardware_inspector_panel)
}
pub fn role_group() -> u32 {
    palette(|p| p.app_hardware_inspector_group)
}
pub fn role_group_header() -> u32 {
    palette(|p| p.app_hardware_inspector_group_header)
}
pub fn role_bar_track() -> u32 {
    palette(|p| p.app_hardware_inspector_bar_track)
}
pub fn role_padding() -> i32 {
    spacing(|s| s.app_hardware_inspector_padding)
}

#[cfg(test)]
mod tests {
    use super::{bar, bar_fill, BAR_HIGH, BAR_LOW, BAR_MIDDLE, BAR_TRACK};

    #[test]
    fn a_reading_warms_up_as_it_fills() {
        assert_eq!(bar(0.0), BAR_LOW);
        assert_eq!(bar(0.69), BAR_LOW);
        assert_eq!(bar(0.7), BAR_MIDDLE);
        assert_eq!(bar(0.89), BAR_MIDDLE);
        assert_eq!(bar(0.9), BAR_HIGH);
        assert_eq!(bar(2.0), BAR_HIGH, "and stays there past full");
        assert_eq!(bar(f64::NAN), BAR_LOW, "an answerless figure stays quiet");
    }

    #[test]
    fn a_bar_is_its_colour_laid_over_the_track_rather_than_the_colour_itself() {
        let fill = bar_fill(0.2);
        assert_ne!(fill, BAR_LOW);
        assert_ne!(fill, BAR_TRACK);
        assert_eq!(fill & 0xff00_0000, 0xff00_0000, "and it is opaque");
    }
}
