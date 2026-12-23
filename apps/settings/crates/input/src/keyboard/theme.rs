//! Keyboard page theme values: colors are u32 in wl_shm ARGB8888 order (dark palette, shared accent
//! marks the active layout) and measurements are surface-local logical pixels.

use crate::theme::{palette, scaled_spacing, shape, spacing, text_pixels};
pub use crate::theme::{
    role_background, role_divider, role_surface as role_header, role_surface as role_panel,
    role_surface_edge as role_panel_edge, role_text, role_text_muted,
};
pub use seeddesk_app_widgets::theme::{button_height, field_height};

macro_rules! theme_fns {
    ($helper:ident -> $ret:ty; $( $(#[$meta:meta])* $name:ident => $field:ident; )*) => {
        $(
            $(#[$meta])*
            pub fn $name() -> $ret {
                $helper(|t| t.$field)
            }
        )*
    };
}

theme_fns! {
    palette -> u32;
    accent => page_keyboard_accent;
    accent_deep => page_keyboard_accent_deep;
    /// A layout row held down. The hovered face is `seeddesk-app-ui`'s standard
    /// tint of the resting one.
    button_pressed => page_keyboard_button_pressed;
    row_selected => page_keyboard_row_selected;
    role_button_edge => page_keyboard_button_edge;
    role_row => page_keyboard_row;
    role_row_hovered => page_keyboard_row_hovered;
    role_row_edge => page_keyboard_row_edge;
}

pub fn field() -> seeddesk_app_widgets::controls::FieldStyle {
    crate::theme::field(text_size())
}

theme_fns! {
    text_pixels -> f32;
    title_size => page_keyboard_title_size;
    text_size => page_keyboard_text_size;
    small_size => page_keyboard_small_size;
}

theme_fns! {
    scaled_spacing -> i32;
    header_height => page_keyboard_header_height;
    heading_height => page_keyboard_heading_height;
    in_use_height => page_keyboard_in_use_height;
    remove_size => page_keyboard_remove_size;
    row_height => page_keyboard_row_height;
}

theme_fns! {
    spacing -> i32;
    role_padding => page_keyboard_padding;
    role_gap => page_keyboard_gap;
    role_in_use_gap => page_keyboard_in_use_gap;
    role_scrollbar_width => page_keyboard_scrollbar_width;
    role_field_padding => page_keyboard_field_padding;
}

/// What is kept free between a column and its scrollbar.
pub fn scrollbar_gap() -> i32 {
    seeddesk_ui::appearance::metric(4)
}

/// One answer of the layout memory: its ring, and words that wrap rather than being shortened.
pub fn radio() -> seeddesk_app_widgets::choice::RadioStyle {
    seeddesk_app_widgets::choice::RadioStyle {
        label_size: text_size(),
        ..seeddesk_app_widgets::choice::RadioStyle::standard()
    }
}
pub fn radio_line() -> i32 {
    seeddesk_ui::appearance::metric(19)
}
pub fn radio_gap() -> i32 {
    seeddesk_ui::appearance::metric(8)
}

pub fn role_radius() -> i32 {
    shape(|s| s.page_keyboard_radius)
}

/// Split-pane sizes for the in-use column (default minus divider gap, minimum readable left width,
/// and minimum list width before the left column yields); the divider uses role_gap().
pub fn in_use_sizes() -> seeddesk_app_widgets::split_pane::Sizes {
    seeddesk_app_widgets::split_pane::Sizes::new(
        scaled_spacing(|s| s.page_keyboard_in_use_sizes) - role_gap(),
        scaled_spacing(|s| s.page_keyboard_in_use_sizes_200),
        scaled_spacing(|s| s.page_keyboard_in_use_sizes_300),
    )
}

pub const WHEEL_ROWS: usize = 3;

/// How far in from the search box's edge its text starts (Original fallback
/// retained for shortcut layout).
pub const FIELD_PADDING: i32 =
    seeddesk_ui::appearance::theme::settings::SettingsSpacing::ORIGINAL.page_keyboard_field_padding;

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 820;
pub const INITIAL_HEIGHT: i32 = 580;

/// The smallest box this page was designed for. The window never gives it
/// less: its own smallest size is worked out from the largest of these.
#[cfg(test)]
pub const MINIMUM_WIDTH: u32 = 660;
#[cfg(test)]
pub const MINIMUM_HEIGHT: u32 = 420;
