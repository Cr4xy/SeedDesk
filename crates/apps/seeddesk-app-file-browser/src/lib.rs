//! Cargo.toml requires empty [workspace] (so parent cargo fmt doesn't fail) and [lints] (since File
//! Explorer's clippy doesn't lint path deps).

pub use seeddesk_app_widgets::animation;
pub use seeddesk_app_window::about;
pub use seeddesk_app_window::footage;
pub mod agent_view;
pub mod app;

pub use seeddesk_app_drawing::canvas;
pub use seeddesk_app_file_ops::archive;
pub use seeddesk_app_file_ops::bulk_rename;
use seeddesk_app_storage::base_directories;
pub use seeddesk_app_widgets::chart;
pub use seeddesk_app_widgets::chip;
pub use seeddesk_app_widgets::choice;
pub mod chooser;
pub use seeddesk_app_documents::commands;
pub use seeddesk_app_file_ops::conflict;
pub use seeddesk_app_file_ops::cross_volume;
pub use seeddesk_app_file_ops::deletion;
pub use seeddesk_app_services::desktop_service;
pub use seeddesk_app_widgets::colour_picker;
pub use seeddesk_app_widgets::combobox;
pub use seeddesk_app_widgets::controls;
pub use seeddesk_app_widgets::date_picker;
pub mod devices;
pub use seeddesk_app_documents::document;
pub use seeddesk_app_widgets::dialog;
pub mod drag;
pub mod explorer_locale;
pub use seeddesk_app_widgets::field;
pub use seeddesk_app_widgets::field_input;
pub mod file_manager;
pub use seeddesk_app_file_listing::file_search;
pub use seeddesk_app_file_ops::file_permissions;
pub use seeddesk_app_file_ops::file_properties;
pub use seeddesk_app_services::file_question;
pub mod file_search_worker;
pub mod files;
pub mod filesystem_scope;
pub mod git;
pub use seeddesk_app_drawing::frames;
pub use seeddesk_app_drawing::geom;
pub use seeddesk_app_drawing::icon;
pub use seeddesk_app_media::frame_png;
pub use seeddesk_app_services::gvfs_protocol;
pub use seeddesk_app_widgets::find_bar;
pub use seeddesk_app_widgets::hidden_characters;
pub mod inspect;
pub use seeddesk_app_widgets::keys;
pub mod layout;
pub use seeddesk_app_drawing::looks;
pub use seeddesk_app_file_listing::listing_intents;
pub use seeddesk_app_file_listing::listing_model;
pub use seeddesk_app_file_listing::listing_worker;
pub use seeddesk_app_services::localization;
pub use seeddesk_app_services::localtime;
pub use seeddesk_app_widgets::menu;
pub mod network;
pub use seeddesk_app_services::network_locations_protocol;
pub use seeddesk_app_services::open_file;
use seeddesk_app_services::open_terminal;
pub use seeddesk_app_services::open_with;
pub use seeddesk_app_storage::owned_work;
pub use seeddesk_app_widgets::number_field;
pub use seeddesk_app_window::notifications;
pub mod paint;
pub use seeddesk_app_media::picture;
pub mod pinned;
pub mod places;
pub mod preferences;
pub use seeddesk_app_media::png;
pub use seeddesk_app_widgets::popover;
pub mod preview;
pub use seeddesk_app_file_ops::moving;
pub use seeddesk_app_file_ops::recovery;
pub use seeddesk_app_services::private_bus;
pub use seeddesk_app_services::regional;
pub use seeddesk_app_widgets::progress;
pub mod remote_places;
pub mod removable;
pub mod settle;
pub use seeddesk_app_documents::rich_text;
pub use seeddesk_app_drawing::shown_text;
pub use seeddesk_app_file_listing::size_frontier;
pub use seeddesk_app_file_listing::sizes;
pub use seeddesk_app_file_ops::share_write;
pub use seeddesk_app_services::removable_devices_protocol;
pub use seeddesk_app_services::resource_choice;
pub use seeddesk_app_storage::saved;
pub use seeddesk_app_ui::search;
pub use seeddesk_app_widgets::scroll_view;
pub use seeddesk_app_widgets::scrollbar;
pub use seeddesk_app_widgets::slider;
pub use seeddesk_app_window::shell;
#[cfg(any(test, feature = "test-support"))]
pub mod style_gallery;
pub use seeddesk_app_drawing::source_location;

pub use seeddesk_app_storage::storage_admission;
pub use seeddesk_app_widgets::split_pane;
pub use seeddesk_ui::stable_list;

pub use seeddesk_app_drawing::text;
pub use seeddesk_app_file_ops::transfer;
pub use seeddesk_app_file_ops::trash;
pub use seeddesk_app_widgets::status_line;
pub use seeddesk_app_widgets::switch;
pub use seeddesk_app_widgets::table;
pub use seeddesk_app_widgets::tabs;
pub use seeddesk_app_widgets::theme;
pub use seeddesk_app_widgets::tooltip;
pub use seeddesk_app_widgets::tree;
pub use seeddesk_app_window::tray;
pub mod views;
pub use seeddesk_app_drawing::widget;
pub use seeddesk_app_storage::watch;
pub mod worker;
/// Waiting for the event itself — a descriptor, a process, a thread, a shared
/// value, a file — rather than sleeping: `crates/seeddesk-wait/`.
pub use seeddesk_wait as wait;

/// How far a file operation has got, in whole percent.
pub use seeddesk_app_file_ops::Progress;

#[cfg(any(test, feature = "test-support"))]
pub mod test_support;

pub use seeddesk_app_storage::child;
pub use seeddesk_app_storage::owned_child;

#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{remove_test_scratch, test_scratch_directory};

pub use seeddesk_app_drawing::widget_source;

pub use seeddesk_app_window::{app_about, app_about_test};

#[cfg(test)]
mod localization_tests;

#[cfg(test)]
mod recent_source_tests;

#[cfg(test)]
mod test_helpers;
