//! Shared application drawing, text, geometry and inspection sources.
pub mod bevel;
pub mod canvas;
pub mod frames;
pub mod geom;
pub mod icon;
pub mod looks;
pub mod motion;
pub mod pixel_font;
pub mod shown_text;
pub mod source_location;
pub mod text;
pub mod theme;
pub mod widget;
pub use seeddesk_app_media::{frame_png, picture, png};
#[cfg(test)]
mod frame_png_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod inspect_test_support;
#[cfg(any(test, feature = "test-support"))]
pub use seeddesk_app_storage::{remove_test_scratch, test_scratch_directory, test_support};
