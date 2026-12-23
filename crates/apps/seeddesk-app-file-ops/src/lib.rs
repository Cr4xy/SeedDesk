//! Admitted file mutation mechanisms, publication and recovery.
pub mod archive;
pub mod bulk_rename;
pub mod conflict;
pub mod cross_volume;
pub mod deletion;
mod file_bytes;
pub mod file_permissions;
pub mod file_properties;
pub mod files;
pub mod moving;
pub mod recovery;
pub use seeddesk_app_services::share_write;
mod space_reserve;
mod stage;
pub mod transfer;
pub mod trash;
#[cfg(test)]
mod vm_probe;
pub use seeddesk_app_file_listing::{diagnostics as explorer_locale, filesystem_scope};
pub use seeddesk_app_services::{gvfs_protocol, localtime, network_locations_protocol, regional};
pub use seeddesk_app_storage::{child, homes, lock, owned_work, saved, work_directory};
pub use seeddesk_wait as wait;
pub type Progress<'a> = dyn FnMut(u8) + 'a;
pub fn ignore_progress(_percent: u8) {}
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{
    remove_test_scratch, test_scratch_directory, test_scratch_root, test_support,
};

#[cfg(test)]
pub use seeddesk_app_media::deflate;
