//! Shared picture codecs, bounded file readers and frame encoding.
pub mod deflate;
pub mod frame_png;
pub mod picture;
pub mod png;
pub use seeddesk_app_storage::{homes, saved};
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{remove_test_scratch, test_scratch_directory, test_support};
