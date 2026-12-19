//! User-session authentication and keyring conversation backends.
pub mod keyring;

pub use seeddesk_core::dbus;
use seeddesk_core::dbus as appearance;

#[cfg(feature = "test-support")]
seeddesk_core::test_only_feature_marker!("seeddesk-session-policy/test-support");
pub mod fingerprint_reader;
pub mod polkit;
pub mod secret_text;
pub mod usb_arrivals;
