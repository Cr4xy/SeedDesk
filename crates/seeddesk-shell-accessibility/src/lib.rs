//! Shell accessibility transport and screen-reader session adapters.
pub mod accessibility;
pub mod screen_reader;

pub use seeddesk_core::dbus;
use seeddesk_core::dbus as appearance;

#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-shell-accessibility/test-support");
