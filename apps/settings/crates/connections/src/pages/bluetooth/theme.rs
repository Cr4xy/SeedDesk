//! Dark-theme u32 colors in wl_shm ARGB8888 format; measurements in surface-local logical pixels.
//! Only Bluetooth blue (radio mark and connected device indicator) is saturated so connected state
//! stands out.

use crate::theme::{palette, scaled_spacing, shape, spacing, text_pixels};
pub use crate::theme::{
    role_background, role_background as role_toolbar, role_divider, role_surface as role_card,
    role_surface as role_header, role_surface_edge as role_card_edge, role_text, role_text_muted,
    role_text_strong,
};
pub use seeddesk_app_widgets::theme::{button_height, field_height};

macro_rules! tokens {
    ($getter:ident -> $ret:ty { $($name:ident => $field:ident),* $(,)? }) => {
        $(
            pub fn $name() -> $ret {
                $getter(|t| t.$field)
            }
        )*
    };
}

pub fn field() -> seeddesk_app_widgets::controls::FieldStyle {
    crate::theme::field(text_size())
}

pub fn mark_connected() -> u32 {
    accent()
}

pub const SIGNAL_BARS: i32 = 4;

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 900;
pub const INITIAL_HEIGHT: i32 = 600;

/// The smallest box this page was designed for. The window never gives it
/// less: its own smallest size is worked out from the largest of these.
#[cfg(test)]
pub const MINIMUM_WIDTH: u32 = 700;
#[cfg(test)]
pub const MINIMUM_HEIGHT: u32 = 400;

tokens!(palette -> u32 {
    accent => page_bluetooth_accent,
    row_selected => page_bluetooth_row_selected,
    role_row_hovered => page_bluetooth_row_hovered,
    role_row_edge => page_bluetooth_row_edge,
    role_section => page_bluetooth_section,
    role_signal_on => page_bluetooth_signal_on,
    role_signal_off => page_bluetooth_signal_off,
    role_mark_remembered => page_bluetooth_mark_remembered,
    role_mark_nearby => page_bluetooth_mark_nearby,
    role_battery_good => page_bluetooth_battery_good,
    role_battery_low => page_bluetooth_battery_low,
    role_battery_empty => page_bluetooth_battery_empty,
});

tokens!(text_pixels -> f32 {
    title_size => page_bluetooth_title_size,
    text_size => page_bluetooth_text_size,
    small_size => page_bluetooth_small_size,
    name_size => page_bluetooth_name_size,
});

tokens!(scaled_spacing -> i32 {
    header_height => page_bluetooth_header_height,
    toolbar_height => page_bluetooth_toolbar_height,
    adapter_width => page_bluetooth_adapter_width,
    search_width => page_bluetooth_search_width,
    action_width => page_bluetooth_action_width,
    forget_width => page_bluetooth_forget_width,
    filter_width => page_bluetooth_filter_width,
    check_size => page_bluetooth_check_size,
    row_height => page_bluetooth_row_height,
    section_height => page_bluetooth_section_height,
    mark_size => page_bluetooth_mark_size,
    mark_column => page_bluetooth_mark_column,
    signal_width => page_bluetooth_signal_width,
    signal_height => page_bluetooth_signal_height,
    state_width => page_bluetooth_state_width,
    battery_width => page_bluetooth_battery_width,
    actions_height => page_bluetooth_actions_height,
    spinner_size => page_bluetooth_spinner_size,
    spinner_thickness => page_bluetooth_spinner_thickness,
});

tokens!(spacing -> i32 {
    role_padding => page_bluetooth_padding,
    role_gap => page_bluetooth_gap,
    role_field_padding => page_bluetooth_field_padding,
    role_scrollbar_width => page_bluetooth_scrollbar_width,
});

tokens!(shape -> i32 {
    role_card_radius => page_bluetooth_card_radius,
});
