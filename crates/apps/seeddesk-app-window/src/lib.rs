//! Reusable native application windows and their resource lifecycle.
pub mod about;
pub mod accessibility;
pub mod app_calls;
pub mod commands;
pub mod footage;
pub mod hosted_content;
pub mod notifications;
pub mod shell;
pub mod tray;
pub use seeddesk_app_drawing::{
    canvas, frames, geom, icon, looks, motion, package_file, pixel_font, shown_text,
    source_location, text, this_file, this_package, widget, widget_source,
};
pub use seeddesk_app_media::{frame_png, picture, png};
pub use seeddesk_app_services::{dbus, localization, private_bus, regional};
pub use seeddesk_app_storage::{child, owned_work};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{
    remove_test_scratch, test_scratch_directory, test_scratch_root, test_support,
};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_widgets::style_gallery;
pub use seeddesk_app_widgets::{
    animation, controls, dialog, field, field_input, keys, menu, popover, scroll_view, scrollbar,
    status_line, theme, tooltip,
};
pub use seeddesk_app_widgets::{
    delegate_text_input, paint_text_field, text_field_metrics, text_field_view,
};

#[cfg(test)]
mod motion_tests;
#[cfg(test)]
pub(crate) mod test_harness;
