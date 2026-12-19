//! Dark-theme u32 colors in wl_shm ARGB8888 order; measurements are surface-local logical pixels.
//! Connection colors carry state: blue=bringing up, green=traffic flowing, amber=no internet,
//! red=failed.

use crate::theme::{palette, scaled_spacing, shape, spacing, text_pixels};
pub use crate::theme::{
    role_background, role_divider, role_surface as role_chrome, role_surface as role_panel,
    role_surface as role_sidebar, role_text, role_text_muted, role_text_strong,
};
use seeddesk_app_widgets::chart::{ChartStyle, FrameLook};
pub use seeddesk_app_widgets::theme::{
    button_height, field_height, small_button_height, small_button_width,
};

macro_rules! tokens {
    ($getter:ident -> $ty:ty { $($name:ident => $field:ident),* $(,)? }) => {
        $(pub fn $name() -> $ty { $getter(|t| t.$field) })*
    };
}

pub const INITIAL_WIDTH: i32 = 1080;
pub const INITIAL_HEIGHT: i32 = 720;
pub const MINIMUM_WIDTH: i32 = 720;
pub const MINIMUM_HEIGHT: i32 = 440;
pub const WHEEL_ROWS: i32 = 3;

tokens!(palette -> u32 {
    row_selected => page_network_row_selected,
    row_focused => page_network_row_focused,
    role_row_hovered => page_network_row_hovered,
    role_connecting => page_network_connecting,
    role_connected => page_network_connected,
    role_limited => page_network_limited,
    role_failed => page_network_failed,
    role_idle => page_network_idle,
    role_unmanaged => page_network_unmanaged,
    role_bar_unlit => page_network_bar_unlit,
    role_locked => page_network_locked,
    role_graph_floor => page_network_graph_floor,
    role_graph_in => page_network_graph_in,
    role_graph_out => page_network_graph_out,
});

tokens!(text_pixels -> f32 {
    text_size => page_network_text_size,
    small_size => page_network_small_size,
    title_size => page_network_title_size,
});

tokens!(scaled_spacing -> i32 {
    margin => page_network_margin,
    toolbar_height => page_network_toolbar_height,
    device_row_height => page_network_device_row_height,
    network_row_height => page_network_network_row_height,
    sheet_width => page_network_sheet_width,
});

tokens!(shape -> i32 { role_radius => page_network_radius });
tokens!(spacing -> i32 {
    role_gap => page_network_gap,
    role_scrollbar_width => page_network_scrollbar_width,
});

pub fn field() -> seeddesk_app_widgets::controls::FieldStyle {
    crate::theme::field(text_size())
}

#[must_use]
pub fn graph_style() -> ChartStyle {
    ChartStyle {
        frame: FrameLook::Rounded {
            radius: role_radius(),
            edge: None,
        },
        face: role_panel(),
        plot_face: Some((role_graph_floor(), 2)),
        inset: (margin(), role_gap()),
        ..ChartStyle::standard()
    }
}

pub fn sidebar_sizes() -> seeddesk_app_widgets::split_pane::Sizes {
    seeddesk_app_widgets::split_pane::Sizes::new(
        scaled_spacing(|s| s.page_network_sidebar_sizes),
        scaled_spacing(|s| s.page_network_sidebar_sizes_180),
        scaled_spacing(|s| s.page_network_sidebar_sizes_380),
    )
}

/// The reserved passphrase status line height at the current text size.
pub fn line_height() -> i32 {
    seeddesk_ui::appearance::metric(20)
}
