//! Read-only file observations, snapshots, selection and search.
pub mod diagnostics;
mod entries;
pub mod file_search;
pub mod files;
pub mod filesystem_scope;
pub mod listing_intents;
pub mod listing_model;
pub mod listing_worker;
pub mod privacy;
pub mod size_frontier;
pub mod size_memory;
pub mod sizes;
pub use diagnostics as explorer_locale;
pub use seeddesk_app_drawing::{widget, widget_source};
pub use seeddesk_app_services::{localtime, regional};
pub use seeddesk_app_storage::{homes, owned_work, queue, work_directory};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{
    remove_test_scratch, test_scratch_directory, test_scratch_root, test_support,
};
pub use seeddesk_app_ui::search;
