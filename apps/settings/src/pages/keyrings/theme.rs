//! Colors are `u32` in `wl_shm` `ARGB8888` order and measurements are surface-local logical pixels.
//! Only the amber accent (locked keyrings and secret rows) is saturated so status/secrets stand out
//! immediately.

use crate::theme::{palette, scaled_spacing, shape, spacing, text_pixels};
pub use crate::theme::{
    role_background, role_divider, role_surface as role_card, role_surface as role_header,
    role_surface as role_sidebar, role_surface_edge as role_card_edge, role_text, role_text_error,
    role_text_muted, role_text_strong, TEXT_MUTED,
};
pub use seeddesk_app_widgets::theme::{button_height, field_height, small_button_height};

macro_rules! theme_fns {
    ($getter:ident -> $ret:ty; $( $(#[$meta:meta])* $name:ident => $field:ident ),+ $(,)?) => {
        $(
            $(#[$meta])*
            pub fn $name() -> $ret {
                $getter(|t| t.$field)
            }
        )+
    };
}

pub fn field() -> seeddesk_app_widgets::controls::FieldStyle {
    crate::theme::field(text_size())
}

/// Left sidebar split-pane sizes: initial width, minimum width keeping its 6 buttons legible, and
/// minimum width left for the card.
pub fn sidebar_sizes() -> seeddesk_app_widgets::split_pane::Sizes {
    seeddesk_app_widgets::split_pane::Sizes::new(
        scaled_spacing(|s| s.page_keyrings_sidebar_sizes),
        scaled_spacing(|s| s.page_keyrings_sidebar_sizes_200),
        280,
    )
}

theme_fns! {
    palette -> u32;
    accent => page_keyrings_accent,
    row_selected => page_keyrings_row_selected,
    role_default_mark => page_keyrings_default_mark,
    role_row_hovered => page_keyrings_row_hovered,
    role_row_edge => page_keyrings_row_edge,
}

theme_fns! {
    text_pixels -> f32;
    title_size => page_keyrings_title_size,
    text_size => page_keyrings_text_size,
    small_size => page_keyrings_small_size,
}

theme_fns! {
    scaled_spacing -> i32;
    header_height => page_keyrings_header_height,
    keyring_row_height => page_keyrings_keyring_row_height,
    item_row_height => page_keyrings_item_row_height,
    item_indent => page_keyrings_item_indent,
    /// How much of a keyring's row its name takes, leaving the rest for the line
    /// under it that says what state it is in.
    keyring_label_height => page_keyrings_keyring_label_height,
    /// The mark that says a keyring is locked, and the one that says it is the
    /// default: both are drawn in a square of this side.
    mark_size => page_keyrings_mark_size,
    label_width => page_keyrings_label_width,
    remove_size => page_keyrings_remove_size,
    attribute_key_width => page_keyrings_attribute_key_width,
    reveal_width => page_keyrings_reveal_width,
    save_width => page_keyrings_save_width,
    dialog_width => page_keyrings_dialog_width,
}

theme_fns! {
    spacing -> i32;
    role_padding => page_keyrings_padding,
    role_gap => page_keyrings_gap,
    role_scrollbar_width => page_keyrings_scrollbar_width,
    role_row_gap => page_keyrings_row_gap,
    role_field_padding => page_keyrings_field_padding,
}

theme_fns! {
    shape -> i32;
    role_card_radius => page_keyrings_card_radius,
}

pub const KEYRING_BUTTON_COLUMNS: i32 = 3;

/// The size the window asks for, which is what `seeddesk-app.toml` requests.
pub const INITIAL_WIDTH: i32 = 940;
pub const INITIAL_HEIGHT: i32 = 620;
/// Below this the column and the detail form stop being able to share a line,
/// and the form stops fitting above the status bar, so the window asks never
/// to be given less. A test works both out from the parts above.
#[cfg(test)]
pub const MINIMUM_WIDTH: u32 = 720;
#[cfg(test)]
pub const MINIMUM_HEIGHT: u32 = 460;
