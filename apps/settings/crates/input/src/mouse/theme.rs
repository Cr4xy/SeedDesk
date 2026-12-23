//! Colors are `u32` `ARGB8888` (matching `wl_shm`) in a dark palette, and sizes are surface-local
//! logical pixels scaled by session text size and theme `Role`. The accent color uniformly marks
//! settings explicitly overridden from desktop defaults.

use crate::theme::{palette, scaled_spacing, shape, spacing};
pub use crate::theme::{
    role_background as background, role_button_disabled as button_disabled,
    role_divider as divider, role_surface as card, role_surface as header, role_surface as rail,
    role_surface_edge as card_edge, role_text as text, role_text_error as text_error,
    role_text_muted as text_muted,
};
use seeddesk_app_drawing::canvas::mix;
use seeddesk_app_widgets::chart::{ChartStyle, FrameLook};
pub use seeddesk_app_widgets::theme::button_height;
pub use seeddesk_ui::appearance::metric;
use seeddesk_ui::appearance::{self, Role};

/// The acceleration curve that is not the one in force is laid nine tenths of
/// the way over the well it is drawn in so it stays comparable to the chosen
/// curve.
const CURVE_IDLE_STRENGTH: f64 = 0.9;
const CURVE_WIDTH: f64 = 2.4;
const CURVE_IDLE_WIDTH: f64 = 1.2;

const TITLE_SIZE: f32 = 18.0;
const TEXT_SIZE: f32 = 13.5;
const SMALL_SIZE: f32 = 11.5;

/// 20 notches give 0.1 steps across libinput's [-1, 1] range with an exact 0.0 midpoint.
pub const SPEED_NOTCHES: i32 = 20;

/// The box the page gets in a Settings window of the size `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 1027;
pub const INITIAL_HEIGHT: i32 = 733;
/// Below this the two columns of settings stop being able to stand beside each
/// other and the practice pad stops being worth drawing, so the window asks
/// never to be given less. A test works both out from the parts below.
pub const MINIMUM_WIDTH: u32 = 800;
pub const MINIMUM_HEIGHT: u32 = 600;

macro_rules! palette_colors {
    ($( $(#[$meta:meta])* $name:ident => $field:ident $(, $role:ident)?; )*) => {
        $(
            $(#[$meta])*
            pub fn $name() -> u32 {
                palette_colors!(@body $field $(, $role)?)
            }
        )*
    };
    (@body $field:ident) => { palette(|p| p.$field) };
    (@body $field:ident, $role:ident) => { appearance::color(palette(|p| p.$field), Role::$role) };
}

palette_colors! {
    well => page_mouse_well;
    well_edge => page_mouse_well_edge;
    text_on_accent => page_mouse_text_on_accent, OnAccent;
    accent => page_mouse_accent, Accent;
    accent_deep => page_mouse_accent_deep, ActiveControl;
    button_edge => page_mouse_button_edge;
    device => page_mouse_device;
    device_selected => page_mouse_device_selected, Selection;
    device_edge => page_mouse_device_edge;
    trail => page_mouse_trail, Accent;
    grid => page_mouse_grid;
}

pub fn override_dot() -> u32 {
    accent()
}

/// The idle acceleration curve laid [`CURVE_IDLE_STRENGTH`] of the way over the
/// well: a chart draws its curves opaque.
#[must_use]
pub fn curve_idle() -> u32 {
    mix(
        palette(|p| p.page_mouse_curve_idle),
        well(),
        1.0 - CURVE_IDLE_STRENGTH,
    )
}

#[must_use]
pub fn curve_width(in_force: bool) -> f64 {
    if in_force {
        CURVE_WIDTH
    } else {
        CURVE_IDLE_WIDTH
    }
}

#[must_use]
pub fn graph_style() -> ChartStyle {
    let inset = spacing(|s| s.page_mouse_graph_inset);
    ChartStyle {
        frame: FrameLook::Rounded {
            radius: shape(|s| s.page_mouse_graph_radius),
            edge: Some(well_edge()),
        },
        face: well(),
        inset: (inset, inset),
        // A curve runs on into the well's margin rather than being cut at
        // the plot, so one running along the floor keeps its whole width.
        overhang: inset,
        grid: grid(),
        ..ChartStyle::standard()
    }
}

macro_rules! scaled_metrics {
    ($($name:ident => $field:ident;)*) => {
        $(
            pub fn $name() -> i32 {
                scaled_spacing(|s| s.$field)
            }
        )*
    };
}

pub fn title_size() -> f32 {
    appearance::text_pixels(TITLE_SIZE)
}
pub fn text_size() -> f32 {
    appearance::text_pixels(TEXT_SIZE)
}
pub fn small_size() -> f32 {
    appearance::text_pixels(SMALL_SIZE)
}
pub fn radius() -> i32 {
    metric(shape(|s| s.page_mouse_radius))
}

#[must_use]
pub fn rail_sizes() -> seeddesk_app_widgets::split_pane::Sizes {
    seeddesk_app_widgets::split_pane::Sizes::new(
        scaled_spacing(|s| s.page_mouse_rail_width),
        scaled_spacing(|s| s.page_mouse_rail_least),
        scaled_spacing(|s| s.page_mouse_settings_least),
    )
}

scaled_metrics! {
    header_height => page_mouse_header_height;
    padding => page_mouse_padding;
    gap => page_mouse_gap;
    device_height => page_mouse_device_height;
    device_gap => page_mouse_device_gap;
    device_glyph => page_mouse_device_glyph;
    card_padding => page_mouse_card_padding;
    card_heading => page_mouse_card_heading;
    speed_card_height => page_mouse_speed_card_height;
    step_size => page_mouse_step_size;
    acceleration_card_height => page_mouse_acceleration_card_height;
    graph_height => page_mouse_graph_height;
    graph_caption => page_mouse_graph_caption;
    switch_height => page_mouse_switch_height;
    switch_padding => page_mouse_switch_padding;
    switch_gap => page_mouse_switch_gap;
    segment_width => page_mouse_segment_width;
    switch_explanation => page_mouse_switch_explanation;
    practice_min_height => page_mouse_practice_min_height;
    lamp_width => page_mouse_lamp_width;
    lamp_height => page_mouse_lamp_height;
    lamp_min_height => page_mouse_lamp_min_height;
    lamp_gap => page_mouse_lamp_gap;
    wheel_reading_width => page_mouse_wheel_reading_width;
}

/// The scrollbars stand in the padding beside what they scroll, which is always kept free.
pub fn scrollbar_width() -> i32 {
    metric(8)
}

#[must_use]
pub fn segmented() -> seeddesk_app_widgets::choice::SegmentedStyle {
    seeddesk_app_widgets::choice::SegmentedStyle {
        label_size: text_size(),
        ..seeddesk_app_widgets::choice::SegmentedStyle::standard()
    }
}
