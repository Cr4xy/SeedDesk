//! Shared document workflows, saving, recovery and print presentation.
pub mod charset;
pub mod commands;
pub mod document;
pub mod markup;
#[cfg(feature = "printing")]
pub mod printing;
pub mod rich_text;
pub use seeddesk_app_widgets::{
    animation, controls, dialog, field, field_input, find_bar, keys, scroll_view, scrollbar,
    slider, status_line, theme, tooltip,
};

pub use seeddesk_app_drawing::{canvas, geom, icon, shown_text, text, widget, widget_source};
pub use seeddesk_app_media::{frame_png, picture};
pub use seeddesk_app_services::{
    desktop_service, file_question, files, localization, localtime, regional,
};
pub use seeddesk_app_storage::{child, homes, lock, owned_work, saved};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{
    remove_test_scratch, test_scratch_directory, test_scratch_root, test_support,
};
pub use seeddesk_app_widgets::input as shell;

#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_widgets::style_gallery;

pub use seeddesk_app_widgets::{choice, number_field};
