//! One shared implementation of application controls and their interaction.
pub mod animation;
pub mod chart;
pub mod chip;
pub mod choice;
pub mod colour_picker;
pub mod combobox;
pub mod commands;
pub mod controls;
pub mod date_picker;
pub mod dialog;
pub mod field;
pub mod field_input;
pub mod find_bar;
/// Kept here for the apps that name it by this path; the desktop shares it
/// from `seeddesk-ui`.
pub use seeddesk_ui::hidden_characters;
pub mod icon_labels;
pub mod input;
pub mod keys;
#[cfg(test)]
mod looks_tests;
pub mod menu;
pub mod number_field;
pub mod outline;
#[cfg(any(test, feature = "test-support"))]
pub mod own_colours;
pub mod popover;
pub mod progress;
pub mod reorder;
pub mod scroll_view;
pub mod scrollbar;
pub mod slider;
pub mod split_pane;
pub mod status_line;
pub mod switch;
pub mod table;
pub mod tabs;
#[cfg(test)]
pub(crate) mod test_harness;
pub mod text_box;
pub mod theme;
pub mod tooltip;
pub mod tree;
pub mod undo;
pub mod zoom_pan;
pub use seeddesk_app_drawing::{
    canvas, frames, geom, icon, looks, motion, package_file, pixel_font, shown_text,
    source_location, text, this_file, this_package, widget, widget_source,
};
pub use seeddesk_app_media::{frame_png, picture, png};
pub use seeddesk_app_services::{files, localization, localtime, regional};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::test_support;
pub use seeddesk_app_storage::{homes, saved};
pub use seeddesk_app_ui::search;

#[cfg(any(test, feature = "test-support"))]
pub mod style_gallery;
