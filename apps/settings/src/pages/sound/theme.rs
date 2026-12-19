//! Central palette and metrics for the Sound page; all colours are `u32` `ARGB8888` matching
//! `wl_shm`, and all dimensions are surface-local logical pixels.

use crate::theme::{palette, scaled_spacing, shape, spacing, text_pixels};
pub use crate::theme::{
    role_background, role_divider, role_surface as role_card, role_surface as role_chrome,
    role_surface_edge as role_card_edge, role_text, role_text_muted, role_text_strong,
};
use seeddesk_app_widgets::chip::ChipStyle;
use seeddesk_app_widgets::status_line::Style;
pub use seeddesk_app_widgets::theme::{
    button_height, button_width, small_button_height, small_text_size, text_size,
};

pub fn card_focused_edge() -> u32 {
    palette(|p| p.page_sound_card_focused_edge)
}

pub fn card_default() -> u32 {
    palette(|p| p.page_sound_card_default)
}

/// Title text height in pixels; ordinary and small text sizes are shared across windows
/// (`text_size`, `small_text_size`).
pub fn title_text_size() -> f32 {
    text_pixels(|t| t.page_sound_title_text_size)
}

pub fn toolbar_height() -> i32 {
    scaled_spacing(|s| s.page_sound_toolbar_height)
}

/// Refusal notice bar shown above the status line until the next user action, drawn on the bar
/// background with no top rule.
#[must_use]
pub fn notice() -> Style {
    Style {
        height: scaled_spacing(|s| s.page_sound_notice),
        ground: Some(role_chrome()),
        divider: None,
        size: text_size(),
        ..Style::standard()
    }
}

/// Maximum chip label width before truncation so long connector or card-profile names keep chip
/// rows single-line.
pub fn chip_max_width() -> i32 {
    scaled_spacing(|s| s.page_sound_chip_max_width)
}

/// One swatch of colour, which is as tall as a chip and square.
pub fn swatch_width() -> i32 {
    scaled_spacing(|s| s.page_sound_swatch_width)
}

/// How much room the reading beside a slider is given, so every reading in the
/// window lines up.
pub fn reading_width() -> i32 {
    scaled_spacing(|s| s.page_sound_reading_width)
}

pub fn wheel_rows() -> i32 {
    scaled_spacing(|s| s.page_sound_wheel_rows)
}

/// UI ceiling (150%): the server allows higher volumes and machines may already exceed this, but
/// page controls cap here to avoid sound-card distortion.
pub const MAXIMUM_PERCENT: i32 = 150;

pub fn meter_height() -> i32 {
    seeddesk_ui::appearance::metric(8)
}

pub fn meter_reading_width() -> i32 {
    seeddesk_ui::appearance::metric(120)
}

/// Silence threshold (-60.0 dBFS) for the input meter; samples quieter than this are treated as
/// silence because muted/off microphones still emit faint hardware hiss.
pub const METER_FLOOR_DB: f32 = -60.0;

#[must_use]
pub fn is_silence(peak: f32) -> bool {
    meter_length(peak) == 0
}

/// How far along the bar a sample level stands, in thousandths of it. The
/// bar runs in decibels, as hearing does, so speech at an ordinary distance
/// fills a good part of it rather than a sliver.
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub fn meter_length(amplitude: f32) -> i32 {
    if !amplitude.is_finite() || amplitude <= 0.0 {
        return 0;
    }
    let decibels = 20.0 * amplitude.log10();
    let fraction = ((decibels - METER_FLOOR_DB) / -METER_FLOOR_DB).clamp(0.0, 1.0);
    (fraction * 1000.0).round() as i32
}

#[must_use]
pub fn meter_peak() -> seeddesk_app_widgets::progress::ProgressStyle {
    seeddesk_app_widgets::progress::ProgressStyle::standard().filled_with(role_fill_muted())
}

/// Average input-level bar drawn directly over `meter_peak`, so `track` is `None`.
#[must_use]
pub fn meter_average() -> seeddesk_app_widgets::progress::ProgressStyle {
    seeddesk_app_widgets::progress::ProgressStyle {
        track: None,
        ..seeddesk_app_widgets::progress::ProgressStyle::standard()
    }
}

/// Must match seeddesk-app.toml initial window size.
pub const INITIAL_WIDTH: i32 = 1100;
pub const INITIAL_HEIGHT: i32 = 760;

#[must_use]
pub fn chip() -> ChipStyle {
    ChipStyle {
        label_size: small_text_size(),
        ..ChipStyle::standard()
    }
}

#[must_use]
pub fn badge(colour: u32) -> ChipStyle {
    let disabled = crate::theme::role_button_disabled();
    ChipStyle {
        label_size: small_text_size(),
        padding: spacing(|s| s.page_sound_badge_padding),
        ..ChipStyle::coloured(disabled, disabled, colour)
    }
}

/// The smallest box this page was designed for. The window never gives it
/// less: its own smallest size is worked out from the largest of these.
#[cfg(test)]
pub const MINIMUM_WIDTH: u32 = 520;
#[cfg(test)]
pub const MINIMUM_HEIGHT: u32 = 320;

pub fn role_text_warning() -> u32 {
    palette(|p| p.page_sound_text_warning)
}
pub fn role_text_success() -> u32 {
    palette(|p| p.page_sound_text_success)
}
pub fn role_fill_muted() -> u32 {
    palette(|p| p.page_sound_fill_muted)
}
pub fn role_fill_loud() -> u32 {
    palette(|p| p.page_sound_fill_loud)
}
pub fn role_gap() -> i32 {
    spacing(|s| s.page_sound_gap)
}
pub fn role_padding() -> i32 {
    spacing(|s| s.page_sound_padding)
}
pub fn role_card_radius() -> i32 {
    shape(|s| s.page_sound_card_radius)
}
pub fn role_badge_height() -> i32 {
    spacing(|s| s.page_sound_badge_height)
}
pub fn role_badge_gap() -> i32 {
    spacing(|s| s.page_sound_badge_gap)
}
pub fn role_chip_gap() -> i32 {
    spacing(|s| s.page_sound_chip_gap)
}
pub fn role_scrollbar_width() -> i32 {
    spacing(|s| s.page_sound_scrollbar_width)
}
pub fn role_wheel_percent() -> i32 {
    spacing(|s| s.page_sound_wheel_percent)
}
pub fn role_step_percent() -> i32 {
    spacing(|s| s.page_sound_step_percent)
}
pub fn role_coarse_step_percent() -> i32 {
    spacing(|s| s.page_sound_coarse_step_percent)
}
/// A balance runs from all the way left to all the way right, counted in
/// hundredths so it is a whole number like every other slider here.
pub fn role_balance_range() -> i32 {
    spacing(|s| s.page_sound_balance_range)
}
