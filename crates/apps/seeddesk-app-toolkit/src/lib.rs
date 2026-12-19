//! Keep empty [workspace] and [lints] in Cargo.toml: without them root workspace breaks cargo fmt
//! --all and app clippy skips this path dep.

pub use seeddesk_app_widgets::animation;
pub use seeddesk_app_window::about;
pub use seeddesk_app_window::accessibility;
pub use seeddesk_app_window::app_calls;

pub use seeddesk_app_documents::charset;
pub use seeddesk_app_documents::commands;
pub use seeddesk_app_documents::document;
pub use seeddesk_app_documents::markup;
pub use seeddesk_app_drawing::canvas;
pub use seeddesk_app_drawing::frames;
pub use seeddesk_app_drawing::geom;
pub use seeddesk_app_drawing::icon;
pub use seeddesk_app_drawing::looks;
pub use seeddesk_app_media::deflate;
pub use seeddesk_app_media::frame_png;
pub use seeddesk_app_services::associations;
pub use seeddesk_app_services::background_portal;
pub use seeddesk_app_services::broker_socket;
pub use seeddesk_app_services::dbus;
pub use seeddesk_app_services::default_applications;
pub use seeddesk_app_services::desktop_service;
pub use seeddesk_app_services::file_question;
pub use seeddesk_app_services::gvfs_protocol;
pub use seeddesk_app_services::keyring;
pub use seeddesk_app_services::localization;
pub use seeddesk_app_services::localtime;
pub use seeddesk_app_services::network_locations_protocol;
pub use seeddesk_app_services::open_file;
pub use seeddesk_app_services::open_with;
pub use seeddesk_app_storage::guarded_stack;
pub use seeddesk_app_storage::homes;
pub use seeddesk_app_storage::lock;
pub use seeddesk_app_storage::owned_work;
pub use seeddesk_app_storage::wake_channel;
pub use seeddesk_app_widgets::chart;
pub use seeddesk_app_widgets::chip;
pub use seeddesk_app_widgets::choice;
pub use seeddesk_app_widgets::colour_picker;
pub use seeddesk_app_widgets::combobox;
pub use seeddesk_app_widgets::controls;
pub use seeddesk_app_widgets::date_picker;
pub use seeddesk_app_widgets::dialog;
pub use seeddesk_app_widgets::field;
pub use seeddesk_app_widgets::field_input;
pub use seeddesk_app_widgets::find_bar;
pub use seeddesk_app_widgets::hidden_characters;
pub use seeddesk_app_widgets::keys;
pub use seeddesk_app_widgets::menu;
pub use seeddesk_app_widgets::number_field;
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_widgets::own_colours;
pub use seeddesk_app_window::footage;
pub use seeddesk_app_window::notifications;
// Keep the native file-exchange vocabulary and pure lifecycle policy identical
// for applications and the desktop without a dependency on the root package.
pub use seeddesk_app_documents::printing;
pub use seeddesk_app_documents::rich_text;
pub use seeddesk_app_drawing::pixel_font;
pub use seeddesk_app_drawing::shown_text;
pub use seeddesk_app_drawing::source_location;
pub use seeddesk_app_media::picture;
pub use seeddesk_app_media::png;
pub use seeddesk_app_services::obex_protocol;
pub use seeddesk_app_services::private_bus;
pub use seeddesk_app_services::proxy;
pub use seeddesk_app_services::refresh;
pub use seeddesk_app_services::regional;
pub use seeddesk_app_services::removable_devices_protocol;
pub use seeddesk_app_services::resource_choice;
pub use seeddesk_app_services::share_write;
pub use seeddesk_app_storage::queue;
pub use seeddesk_app_storage::saved;
pub use seeddesk_app_ui::paste;
pub use seeddesk_app_ui::search;
pub use seeddesk_app_widgets::popover;
pub use seeddesk_app_widgets::progress;
pub use seeddesk_app_widgets::reorder;
pub use seeddesk_app_widgets::scroll_view;
pub use seeddesk_app_widgets::scrollbar;
pub use seeddesk_app_widgets::slider;
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_widgets::style_gallery;
pub use seeddesk_app_window::shell;
pub use seeddesk_sound as sound;

pub use seeddesk_app_storage::storage_admission;
pub use seeddesk_app_widgets::split_pane;
pub use seeddesk_ui::stable_list;

pub use seeddesk_app_drawing::text;
/// The same bounded Camera Settings contract the desktop generation uses.
pub use seeddesk_app_services::camera_portal;
pub use seeddesk_app_widgets::status_line;
pub use seeddesk_app_widgets::switch;
pub use seeddesk_app_widgets::table;
pub use seeddesk_app_widgets::tabs;
pub use seeddesk_app_widgets::text_box;
pub mod theme;
pub use seeddesk_app_services::user_service_socket;
pub use seeddesk_app_widgets::tooltip;
pub use seeddesk_app_widgets::tree;
pub use seeddesk_app_widgets::undo;
pub use seeddesk_app_window::tray;
/// The same UID-bound account service used by the desktop generation.
#[cfg(feature = "account")]
pub use seeddesk_core::user_profile;
/// Existing transient-secret protection, shared with the session's PAM code.
#[cfg(feature = "account")]
pub mod account_security {
    pub use seeddesk_core::authentication::{wipe, zero_bytes};
}
pub use seeddesk_app_drawing::widget;
pub use seeddesk_app_services::warnings;
pub use seeddesk_app_storage::watch;
pub use seeddesk_app_storage::work_directory;
pub use seeddesk_app_widgets::zoom_pan;
/// Waiting for the event itself — a descriptor, a process, a thread, a shared
/// value, a file — rather than sleeping: `crates/seeddesk-wait/`.
pub use seeddesk_wait as wait;

/// Reports whole percentages only on change via a plain callback (not a channel) to decouple
/// workers from UI/tests; only known-length work reports, otherwise UI shows an indeterminate
/// indicator.
pub type Progress<'a> = dyn FnMut(u8) + 'a;

pub fn ignore_progress(_percent: u8) {}

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use seeddesk_app_storage::child;
pub use seeddesk_app_storage::owned_child;

#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{
    making_test_scratch, remove_test_scratch, test_scratch_directory, test_scratch_root,
};

#[cfg(feature = "integrations")]
pub use seeddesk_core::{hid_access, mutator_events, socket_end};

pub use seeddesk_app_drawing::{package_file, this_file, this_package, widget_source};

pub use seeddesk_app_widgets::{
    delegate_text_input, paint_text_field, text_field_metrics, text_field_view,
};

pub use seeddesk_app_window::{app_about, app_about_test};

#[cfg(test)]
mod document_exit_tests;

#[cfg(test)]
mod localization_tests;

#[cfg(test)]
mod printing_tests;

/// The values a question of which file is asked and answered with. The
/// chooser that asks it is File Explorer's, in `seeddesk-app-file-browser`.
pub mod chooser {
    pub use seeddesk_app_services::file_chooser::{Item, Place, Purpose};
}

/// What a file carried between programs is written as: the native drag and
/// clipboard formats every window reads and writes.
pub mod drag {
    pub use seeddesk_app_ui::file_exchange::*;
}

pub mod files {
    pub use seeddesk_app_services::files::*;
    pub use seeddesk_app_ui::sort::natural_cmp;
}

pub mod places {
    pub use seeddesk_app_storage::homes::{home, session_home, user_directory};
}
